/*
 * Built-in zero-subprocess multi-tier seek thumbnail preview engine.
 *
 * Tier 0: Bounded in-memory LRU BGRA tile cache
 * Tier 1: Storyboard sprite sheets (YouTube/yt-dlp sb0..sb2, HTTP via mpv-net)
 * Tier 2: Read-only demuxer packet cache keyframe extraction (0 disk/net I/O)
 * Tier 3: Lazy in-process FFmpeg keyframe worker (local + sparse HTTP/proxy)
 * Tier 4: In-memory BGRA OSD overlay compositing through the native video output
 */

#include <errno.h>
#include <math.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavformat/avio.h>
#include <libavutil/avutil.h>
#include <libavutil/imgutils.h>
#include <libavutil/pixfmt.h>
#include <libswscale/swscale.h>

#include "common/common.h"
#include "common/msg.h"
#include "demux/demux.h"
#include "misc/bstr.h"
#include "mpv_net.h"
#include "mpv_talloc.h"
#include "options/m_config.h"
#include "options/m_option.h"
#include "options/options.h"
#include "osdep/threads.h"
#include "osdep/timer.h"
#include "player/command.h"
#include "player/core.h"
#include "player/seek_preview.h"
#include "stream/network.h"
#include "stream/stream_fasthttp.h"
#include "video/mp_image.h"

#define SEEK_PREVIEW_BORDER 2
#define SEEK_PREVIEW_SHEET_CACHE 4
#define SEEK_PREVIEW_IDLE_CLOSE_NS MP_TIME_S_TO_NS(15)
#define SEEK_PREVIEW_MAX_PKTS 96

#define OPT_BASE_STRUCT struct seek_preview_opts
const struct m_sub_options seek_preview_conf = {
    .opts = (const struct m_option[]){
        {"seek-preview", OPT_CHOICE(mode,
            {"no", SEEK_PREVIEW_NO},
            {"auto", SEEK_PREVIEW_AUTO},
            {"local", SEEK_PREVIEW_LOCAL},
            {"cached", SEEK_PREVIEW_CACHED},
            {"storyboard", SEEK_PREVIEW_STORYBOARD})},
        {"seek-preview-size", OPT_INT(size), M_RANGE(64, 640)},
        {"seek-preview-cache", OPT_INT(cache_tiles), M_RANGE(8, 512)},
        {"seek-preview-network", OPT_CHOICE(network_mode,
            {"no", SEEK_PREVIEW_NET_NO},
            {"auto", SEEK_PREVIEW_NET_AUTO},
            {"cached", SEEK_PREVIEW_NET_CACHED})},
        {0}
    },
    .size = sizeof(struct seek_preview_opts),
    .defaults = &(const struct seek_preview_opts){
        .mode = SEEK_PREVIEW_AUTO,
        .size = 240,
        .cache_tiles = 128,
        .network_mode = SEEK_PREVIEW_NET_AUTO,
    },
};

enum preview_job_kind {
    JOB_NONE = 0,
    JOB_DEMUX_PACKET = 1,
    JOB_STORYBOARD_FETCH = 2,
    JOB_TIER3_LOCAL = 3,
    JOB_TIER3_REMOTE = 4,
};

struct net_opts_snapshot {
    char *user_agent;
    char *referer;
    char *custom_headers;
    char *http_proxy;
    char *no_proxy;
    char *cookie_header;
    double timeout_secs;
    bool tls_verify;
    bool proxy_http1_only;
};

struct tile_cache_entry {
    double req_pts;
    double kf_pts;
    double tol_secs;
    int w;
    int h;
    int bw;
    int bh;
    int stride;
    uint8_t *bgra; // bordered BGRA buffer ((w+4) x (h+4))
    const char *source;
    uint64_t lru_tick;
};

struct storyboard_frag {
    char *url;
    double start_pts;
    double end_pts;
    int rows;
    int cols;
    int tile_w;
    int tile_h;
};

struct sheet_cache_entry {
    char *url;
    int w;
    int h;
    int stride;
    uint8_t *bgra;
    uint64_t lru_tick;
};

struct preview_job {
    enum preview_job_kind kind;
    uint64_t gen;
    uint64_t file_gen;
    double target_pts;
    double kf_pts;
    double tol_secs;
    int x, y, w, h;
    // Tier 2
    AVPacket *avpkt;
    AVCodecParameters *codecpar;
    // Tier 1
    char *sb_url;
    double sb_frag_start;
    double sb_frag_end;
    int sb_rows;
    int sb_cols;
    int sb_tile_w;
    int sb_tile_h;
    // Tier 3
    char *media_url;
    struct net_opts_snapshot net;
};

struct ready_tile {
    uint64_t gen;
    uint64_t file_gen;
    double req_pts;
    double kf_pts;
    double tol_secs;
    int x, y, w, h;
    int bw, bh, stride;
    uint8_t *bgra;
    const char *source;
};

struct tier3_avio_ctx {
    MpvNetStream *net;
    int64_t pos;
    int64_t size;
    volatile uint8_t *cancel_flag;
};

struct seek_preview_ctx {
    struct MPContext *mpctx;
    mp_mutex lock;
    mp_cond cond;
    mp_thread worker;
    bool worker_started;
    bool shutdown;
    bool visible;

    atomic_uint_fast64_t latest_gen;
    uint64_t req_gen;
    uint64_t file_gen;
    uint64_t lru_counter;
    volatile uint8_t job_cancel;

    struct preview_job pending;
    bool has_pending;

    atomic_bool has_ready;
    struct ready_tile ready;
    bool has_ready_payload;

    // Tier 0 tile cache (main-thread owned, cleared on reset)
    struct tile_cache_entry *tiles;
    int num_tiles;
    int cap_tiles;

    // Tier 1 storyboards (main-thread reads/writes list)
    struct storyboard_frag *frags;
    int num_frags;
    double frag_cursor_pts;

    // Tier 1 decoded sprite sheets (mutex-protected for main + worker)
    struct sheet_cache_entry sheets[SEEK_PREVIEW_SHEET_CACHE];

    // Overlay / telemetry state (main-thread owned)
    bool active;
    bool external_output; // deliver frames to the host (no OSD overlay)
    uint8_t *frame_data;  // tightly packed BGRA, no border
    int frame_w, frame_h, frame_stride;
    double frame_pts;
    const char *frame_source;
    int64_t frame_serial;
    bool remote_unsupported;
    const char *last_source;
    double last_shown_pts;
    int last_x, last_y, last_w, last_h;

    // Worker-only persistent state (no lock needed)
    uint64_t worker_file_gen;
    AVCodecContext *tier2_dec;
    enum AVCodecID tier2_codec_id;
    int tier2_extradata_size;

    char *tier3_url;
    bool tier3_is_remote;
    AVFormatContext *tier3_fmt;
    AVCodecContext *tier3_dec;
    AVIOContext *tier3_avio;
    struct tier3_avio_ctx tier3_io;
    int tier3_vstream;
    MpvNetStream *active_tier3_net; // protected by lock for instant cancel
    struct SwsContext *sws_ctx;
    struct SwsContext *main_sws_ctx;
};

static bool is_http_or_https(const char *s)
{
    if (!s)
        return false;
    bstr b = bstr0(s);
    return bstr_case_startswith(b, bstr0("http://")) ||
           bstr_case_startswith(b, bstr0("https://"));
}

static bool has_unsupported_scheme(const char *s)
{
    if (!s || !s[0])
        return true;
    if (is_http_or_https(s))
        return false;
    // Allow file:// or plain local paths; skip synthetic/pseudo protocols
    if (bstr_case_startswith(bstr0(s), bstr0("file://")))
        return false;
    const char *sep = strstr(s, "://");
    return sep != NULL;
}

static bool is_manifest_path(const char *url)
{
    if (!url)
        return false;
    bstr path = bstr0(url);
    bstr_split_tok(path, "?", &path, &(bstr){0});
    bstr_split_tok(path, "#", &path, &(bstr){0});
    return bstr_case_endswith(path, bstr0(".m3u8")) ||
           bstr_case_endswith(path, bstr0(".mpd"));
}

static void net_opts_snapshot_free(struct net_opts_snapshot *n)
{
    free(n->user_agent);
    free(n->referer);
    free(n->custom_headers);
    free(n->http_proxy);
    free(n->no_proxy);
    free(n->cookie_header);
    memset(n, 0, sizeof(*n));
}

static struct net_opts_snapshot snapshot_net_opts(struct MPContext *mpctx,
                                                  const char *target_url)
{
    struct net_opts_snapshot snap = {
        .timeout_secs = 5.0,
        .tls_verify = true,
    };
    struct mp_network_opts *net = mpctx->opts ? mpctx->opts->network_opts : NULL;
    if (!net)
        return snap;

    if (net->useragent && net->useragent[0])
        snap.user_agent = strdup(net->useragent);
    if (net->referrer && net->referrer[0])
        snap.referer = strdup(net->referrer);
    if (net->http_proxy && net->http_proxy[0])
        snap.http_proxy = strdup(net->http_proxy);
    if (net->no_proxy)
        snap.no_proxy = strdup(net->no_proxy);
    snap.proxy_http1_only = net->http_proxy_http1;
    snap.tls_verify = net->tls_verify;
    if (net->timeout > 0.0)
        snap.timeout_secs = fmin(fmax(net->timeout, 1.0), 8.0);

    if (net->http_header_fields) {
        size_t total = 1;
        for (int i = 0; net->http_header_fields[i]; i++)
            total += strlen(net->http_header_fields[i]) + 2;
        char *buf = malloc(total);
        if (buf) {
            buf[0] = '\0';
            for (int i = 0; net->http_header_fields[i]; i++) {
                strcat(buf, net->http_header_fields[i]);
                strcat(buf, "\r\n");
            }
            if (buf[0])
                snap.custom_headers = buf;
            else
                free(buf);
        }
    }

    if (target_url && is_http_or_https(target_url)) {
        void *tmp = talloc_new(NULL);
        char *ck = mp_fasthttp_extract_cookie_header(tmp, mpctx->global, mpctx->log,
                                                     net, target_url);
        if (ck && ck[0])
            snap.cookie_header = strdup(ck);
        talloc_free(tmp);
    }

    return snap;
}

static void preview_job_clear(struct preview_job *job)
{
    if (job->avpkt)
        av_packet_free(&job->avpkt);
    if (job->codecpar)
        avcodec_parameters_free(&job->codecpar);
    free(job->sb_url);
    free(job->media_url);
    net_opts_snapshot_free(&job->net);
    memset(job, 0, sizeof(*job));
}

static void free_tile_entry(struct tile_cache_entry *e)
{
    free(e->bgra);
    memset(e, 0, sizeof(*e));
}

static void free_sheet_entry(struct sheet_cache_entry *e)
{
    free(e->url);
    free(e->bgra);
    memset(e, 0, sizeof(*e));
}

static void worker_close_tier2(struct seek_preview_ctx *sp)
{
    if (sp->tier2_dec)
        avcodec_free_context(&sp->tier2_dec);
    sp->tier2_codec_id = AV_CODEC_ID_NONE;
    sp->tier2_extradata_size = 0;
}

static void worker_close_tier3(struct seek_preview_ctx *sp)
{
    if (sp->tier3_dec)
        avcodec_free_context(&sp->tier3_dec);
    if (sp->tier3_fmt) {
        if (sp->tier3_is_remote)
            sp->tier3_fmt->pb = NULL;
        avformat_close_input(&sp->tier3_fmt);
    }
    if (sp->tier3_avio) {
        av_freep(&sp->tier3_avio->buffer);
        avio_context_free(&sp->tier3_avio);
    }
    if (sp->tier3_io.net) {
        mp_mutex_lock(&sp->lock);
        sp->active_tier3_net = NULL;
        mp_mutex_unlock(&sp->lock);
        mpv_net_stream_close(sp->tier3_io.net);
        sp->tier3_io.net = NULL;
    }
    memset(&sp->tier3_io, 0, sizeof(sp->tier3_io));
    free(sp->tier3_url);
    sp->tier3_url = NULL;
    sp->tier3_is_remote = false;
    sp->tier3_vstream = -1;
}

// Convert planar/packed BGRA or YUV source into a bordered premultiplied BGRA tile.
static uint8_t *bgra_from_src_pixels(struct SwsContext **sws_cache,
                                     const uint8_t *const src_slices[4],
                                     const int src_stride[4],
                                     int src_w, int src_h,
                                     enum AVPixelFormat src_fmt,
                                     bool is_hdr,
                                     int dst_w, int dst_h,
                                     int *out_bw, int *out_bh, int *out_stride)
{
    if (src_w <= 0 || src_h <= 0 || dst_w <= 0 || dst_h <= 0)
        return NULL;

    int b = SEEK_PREVIEW_BORDER;
    int bw = dst_w + 2 * b;
    int bh = dst_h + 2 * b;
    int bstride = bw * 4;

    uint8_t *buf = malloc((size_t)bstride * (size_t)bh);
    if (!buf)
        return NULL;

    // Premultiplied dark outer frame (BGRA = 18, 18, 18, 235)
    for (int y = 0; y < bh; y++) {
        uint8_t *row = buf + (size_t)y * (size_t)bstride;
        for (int x = 0; x < bw; x++) {
            row[x * 4 + 0] = 18;
            row[x * 4 + 1] = 18;
            row[x * 4 + 2] = 18;
            row[x * 4 + 3] = 235;
        }
    }

    // Center interior destination pointer inside the border
    uint8_t *dst_ptr = buf + (size_t)b * (size_t)bstride + (size_t)b * 4;
    if (src_fmt == AV_PIX_FMT_BGRA && src_w == dst_w && src_h == dst_h) {
        for (int y = 0; y < dst_h; y++) {
            memcpy(dst_ptr + (size_t)y * (size_t)bstride,
                   src_slices[0] + (size_t)y * (size_t)src_stride[0],
                   (size_t)dst_w * 4);
        }
    } else {
        struct SwsContext *sws = sws_getCachedContext(
            sws_cache ? *sws_cache : NULL,
            src_w, src_h, src_fmt,
            dst_w, dst_h, AV_PIX_FMT_BGRA,
            SWS_FAST_BILINEAR, NULL, NULL, NULL);
        if (!sws) {
            free(buf);
            return NULL;
        }
        if (sws_cache)
            *sws_cache = sws;

        uint8_t *dst_slices[4] = { dst_ptr, NULL, NULL, NULL };
        int dst_strides[4] = { bstride, 0, 0, 0 };
        sws_scale(sws, src_slices, src_stride, 0, src_h, dst_slices, dst_strides);
    }

    // Ensure opaque alpha on decoded video/image pixels and gentle HDR lift
    for (int y = 0; y < dst_h; y++) {
        uint8_t *p = dst_ptr + (size_t)y * (size_t)bstride;
        if (is_hdr) {
            for (int x = 0; x < dst_w; x++) {
                uint8_t *px = p + x * 4;
                for (int c = 0; c < 3; c++) {
                    double v = px[c] / 255.0;
                    v = pow(v, 0.72) * 1.15;
                    int iv = (int)(fmin(v, 1.0) * 255.0 + 0.5);
                    px[c] = (uint8_t)(iv < 0 ? 0 : (iv > 255 ? 255 : iv));
                }
                px[3] = 255;
            }
        } else {
            for (int x = 0; x < dst_w; x++)
                p[x * 4 + 3] = 255;
        }
    }

    // 1px subtle inner highlight rim on the image edge for contrast
    for (int y = 0; y < dst_h; y++) {
        uint8_t *p = dst_ptr + (size_t)y * (size_t)bstride;
        for (int x = 0; x < dst_w; x++) {
            if (x == 0 || x == dst_w - 1 || y == 0 || y == dst_h - 1) {
                uint8_t *px = p + x * 4;
                px[0] = (uint8_t)((px[0] * 3 + 220) / 4);
                px[1] = (uint8_t)((px[1] * 3 + 220) / 4);
                px[2] = (uint8_t)((px[2] * 3 + 220) / 4);
            }
        }
    }

    *out_bw = bw;
    *out_bh = bh;
    *out_stride = bstride;
    return buf;
}

static uint8_t *bgra_from_avframe(struct SwsContext **sws_cache,
                                  const AVFrame *frame,
                                  int dst_w, int dst_h,
                                  int *out_bw, int *out_bh, int *out_stride)
{
    if (!frame || frame->width <= 0 || frame->height <= 0)
        return NULL;
    bool is_hdr = (frame->color_trc == AVCOL_TRC_SMPTE2084 ||
                   frame->color_trc == AVCOL_TRC_ARIB_STD_B67);
    const uint8_t *slices[4] = {
        frame->data[0], frame->data[1], frame->data[2], frame->data[3]
    };
    return bgra_from_src_pixels(sws_cache, slices, frame->linesize,
                                frame->width, frame->height,
                                (enum AVPixelFormat)frame->format,
                                is_hdr, dst_w, dst_h,
                                out_bw, out_bh, out_stride);
}

static uint8_t *crop_sheet_to_bordered_bgra(struct SwsContext **sws_cache,
                                            const struct sheet_cache_entry *sheet,
                                            int row, int col,
                                            int tile_w, int tile_h,
                                            int dst_w, int dst_h,
                                            int *out_bw, int *out_bh, int *out_stride)
{
    if (!sheet || !sheet->bgra || sheet->w <= 0 || sheet->h <= 0)
        return NULL;
    if (tile_w <= 0 || tile_h <= 0)
        return NULL;

    int cx = col * tile_w;
    int cy = row * tile_h;
    if (cx < 0 || cy < 0 || cx >= sheet->w || cy >= sheet->h)
        return NULL;
    int cw = MPMIN(tile_w, sheet->w - cx);
    int ch = MPMIN(tile_h, sheet->h - cy);
    if (cw <= 0 || ch <= 0)
        return NULL;

    const uint8_t *src_ptr = sheet->bgra + (size_t)cy * (size_t)sheet->stride + (size_t)cx * 4;
    const uint8_t *slices[4] = { src_ptr, NULL, NULL, NULL };
    int strides[4] = { sheet->stride, 0, 0, 0 };
    return bgra_from_src_pixels(sws_cache, slices, strides,
                                cw, ch, AV_PIX_FMT_BGRA, false,
                                dst_w, dst_h, out_bw, out_bh, out_stride);
}

static struct tile_cache_entry *tier0_lookup(struct seek_preview_ctx *sp,
                                             double pts, double kf_pts,
                                             int w, int h)
{
    struct tile_cache_entry *best = NULL;
    double best_dist = 1e18;
    for (int i = 0; i < sp->num_tiles; i++) {
        struct tile_cache_entry *e = &sp->tiles[i];
        if (!e->bgra || abs(e->w - w) > 2 || abs(e->h - h) > 2)
            continue;
        if (kf_pts != MP_NOPTS_VALUE && e->kf_pts != MP_NOPTS_VALUE &&
            fabs(e->kf_pts - kf_pts) < 0.05) {
            e->lru_tick = ++sp->lru_counter;
            return e;
        }
        double d = fabs(e->req_pts - pts);
        if (d <= e->tol_secs && d < best_dist) {
            best = e;
            best_dist = d;
        }
    }
    if (best)
        best->lru_tick = ++sp->lru_counter;
    return best;
}

static void tier0_insert(struct seek_preview_ctx *sp,
                         double req_pts, double kf_pts, double tol_secs,
                         int w, int h, int bw, int bh, int stride,
                         uint8_t *bgra, const char *source)
{
    if (!bgra || sp->cap_tiles <= 0) {
        free(bgra);
        return;
    }

    // Replace existing matching slot if present
    for (int i = 0; i < sp->num_tiles; i++) {
        struct tile_cache_entry *e = &sp->tiles[i];
        if (abs(e->w - w) <= 2 && abs(e->h - h) <= 2 &&
            ((kf_pts != MP_NOPTS_VALUE && e->kf_pts != MP_NOPTS_VALUE &&
              fabs(e->kf_pts - kf_pts) < 0.05) ||
             fabs(e->req_pts - req_pts) <= 0.15))
        {
            free(e->bgra);
            e->bgra = bgra;
            e->req_pts = req_pts;
            e->kf_pts = kf_pts;
            e->tol_secs = tol_secs;
            e->w = w;
            e->h = h;
            e->bw = bw;
            e->bh = bh;
            e->stride = stride;
            e->source = source;
            e->lru_tick = ++sp->lru_counter;
            return;
        }
    }

    int slot = -1;
    if (sp->num_tiles < sp->cap_tiles) {
        if (!sp->tiles)
            sp->tiles = calloc((size_t)sp->cap_tiles, sizeof(*sp->tiles));
        if (!sp->tiles) {
            free(bgra);
            return;
        }
        slot = sp->num_tiles++;
    } else {
        uint64_t oldest = UINT64_MAX;
        for (int i = 0; i < sp->num_tiles; i++) {
            if (sp->tiles[i].lru_tick < oldest) {
                oldest = sp->tiles[i].lru_tick;
                slot = i;
            }
        }
        if (slot >= 0)
            free_tile_entry(&sp->tiles[slot]);
    }

    if (slot < 0) {
        free(bgra);
        return;
    }

    sp->tiles[slot] = (struct tile_cache_entry){
        .req_pts = req_pts,
        .kf_pts = kf_pts,
        .tol_secs = tol_secs,
        .w = w,
        .h = h,
        .bw = bw,
        .bh = bh,
        .stride = stride,
        .bgra = bgra,
        .source = source,
        .lru_tick = ++sp->lru_counter,
    };
}

static struct sheet_cache_entry *sheet_lookup_locked(struct seek_preview_ctx *sp,
                                                     const char *url)
{
    if (!url)
        return NULL;
    for (int i = 0; i < SEEK_PREVIEW_SHEET_CACHE; i++) {
        struct sheet_cache_entry *s = &sp->sheets[i];
        if (s->url && s->bgra && strcmp(s->url, url) == 0) {
            s->lru_tick = ++sp->lru_counter;
            return s;
        }
    }
    return NULL;
}

static const struct sheet_cache_entry *sheet_insert_locked(struct seek_preview_ctx *sp,
                                                           const char *url,
                                                           int w, int h, int stride,
                                                           uint8_t *bgra)
{
    int slot = 0;
    uint64_t oldest = UINT64_MAX;
    for (int i = 0; i < SEEK_PREVIEW_SHEET_CACHE; i++) {
        if (!sp->sheets[i].bgra) {
            slot = i;
            break;
        }
        if (sp->sheets[i].lru_tick < oldest) {
            oldest = sp->sheets[i].lru_tick;
            slot = i;
        }
    }
    free_sheet_entry(&sp->sheets[slot]);
    sp->sheets[slot] = (struct sheet_cache_entry){
        .url = strdup(url),
        .w = w,
        .h = h,
        .stride = stride,
        .bgra = bgra,
        .lru_tick = ++sp->lru_counter,
    };
    return &sp->sheets[slot];
}

static void apply_overlay_buffer(struct seek_preview_ctx *sp,
                                   const uint8_t *bgra,
                                   int bw, int bh, int stride,
                                   int x, int y,
                                   const char *source, double pts)
{
    struct MPContext *mpctx = sp->mpctx;
    int b = SEEK_PREVIEW_BORDER;

    if (sp->external_output) {
        int iw = bw - 2 * b;
        int ih = bh - 2 * b;
        if (iw <= 0 || ih <= 0)
            return;
        uint8_t *copy = malloc((size_t)iw * 4 * (size_t)ih);
        if (!copy)
            return;
        for (int row = 0; row < ih; row++) {
            memcpy(copy + (size_t)row * (size_t)iw * 4,
                   bgra + (size_t)(row + b) * (size_t)stride + (size_t)b * 4,
                   (size_t)iw * 4);
        }
        free(sp->frame_data);
        sp->frame_data = copy;
        sp->frame_w = iw;
        sp->frame_h = ih;
        sp->frame_stride = iw * 4;
        sp->frame_pts = pts;
        sp->frame_source = source ? source : "none";
        sp->frame_serial++;
        sp->active = true;
        sp->last_source = sp->frame_source;
        sp->last_shown_pts = pts;
        sp->last_w = iw;
        sp->last_h = ih;
        mp_notify_property(mpctx, "seek-preview-serial");
        return;
    }

    struct mp_image *img = mp_image_alloc(IMGFMT_BGRA, bw, bh);
    if (!img)
        return;

    for (int row = 0; row < bh; row++) {
        memcpy(img->planes[0] + (size_t)row * (size_t)img->stride[0],
               bgra + (size_t)row * (size_t)stride,
               (size_t)bw * 4);
    }

    int ox = x - b;
    int oy = y - b;
    if (ox < 0)
        ox = 0;
    if (oy < 0)
        oy = 0;

    mp_set_internal_overlay(mpctx, MP_INTERNAL_OVERLAY_SEEK_PREVIEW,
                            img, ox, oy, bw, bh);
    sp->active = true;
    sp->last_source = source ? source : "none";
    sp->last_shown_pts = pts;
    sp->last_x = x;
    sp->last_y = y;
    sp->last_w = bw - 2 * b;
    sp->last_h = bh - 2 * b;
}

static enum AVCodecID detect_image_codec(const uint8_t *data, size_t len)
{
    if (len >= 3 && data[0] == 0xFF && data[1] == 0xD8 && data[2] == 0xFF)
        return AV_CODEC_ID_MJPEG;
    if (len >= 8 && data[0] == 0x89 && data[1] == 'P' && data[2] == 'N' && data[3] == 'G')
        return AV_CODEC_ID_PNG;
    if (len >= 12 && memcmp(data, "RIFF", 4) == 0 && memcmp(data + 8, "WEBP", 4) == 0)
        return AV_CODEC_ID_WEBP;
    return AV_CODEC_ID_NONE;
}

static bool decode_single_packet(AVCodecContext *dec, AVPacket *pkt, AVFrame *out_frame)
{
    avcodec_flush_buffers(dec);
    if (avcodec_send_packet(dec, pkt) < 0)
        return false;
    int r = avcodec_receive_frame(dec, out_frame);
    if (r == AVERROR(EAGAIN)) {
        avcodec_send_packet(dec, NULL);
        r = avcodec_receive_frame(dec, out_frame);
    }
    return r >= 0 && out_frame->width > 0 && out_frame->height > 0;
}

static bool worker_run_tier2(struct seek_preview_ctx *sp, struct preview_job *job,
                             uint8_t **out_bgra, int *out_bw, int *out_bh, int *out_stride)
{
    if (!job->avpkt || !job->codecpar)
        return false;

    const AVCodecParameters *par = job->codecpar;
    bool need_reopen = !sp->tier2_dec ||
                       sp->tier2_codec_id != par->codec_id ||
                       sp->tier2_dec->width != par->width ||
                       sp->tier2_dec->height != par->height ||
                       sp->tier2_extradata_size != par->extradata_size;
    if (need_reopen) {
        worker_close_tier2(sp);
        const AVCodec *codec = avcodec_find_decoder(par->codec_id);
        if (!codec)
            return false;
        AVCodecContext *dec = avcodec_alloc_context3(codec);
        if (!dec)
            return false;
        if (avcodec_parameters_to_context(dec, par) < 0) {
            avcodec_free_context(&dec);
            return false;
        }
        dec->thread_count = 2;
        dec->skip_loop_filter = AVDISCARD_ALL;
        dec->flags2 |= AV_CODEC_FLAG2_FAST;
        if (avcodec_open2(dec, codec, NULL) < 0) {
            avcodec_free_context(&dec);
            return false;
        }
        sp->tier2_dec = dec;
        sp->tier2_codec_id = par->codec_id;
        sp->tier2_extradata_size = par->extradata_size;
    }

    AVFrame *frame = av_frame_alloc();
    if (!frame)
        return false;

    bool ok = false;
    if (decode_single_packet(sp->tier2_dec, job->avpkt, frame)) {
        uint8_t *bgra = bgra_from_avframe(&sp->sws_ctx, frame, job->w, job->h,
                                          out_bw, out_bh, out_stride);
        if (bgra) {
            *out_bgra = bgra;
            ok = true;
        }
    }
    av_frame_free(&frame);
    return ok;
}

static bool worker_run_tier1(struct seek_preview_ctx *sp, struct preview_job *job,
                             uint8_t **out_bgra, int *out_bw, int *out_bh, int *out_stride)
{
    if (!job->sb_url || job->sb_rows <= 0 || job->sb_cols <= 0)
        return false;

    int total_tiles = job->sb_rows * job->sb_cols;
    double frag_dur = job->sb_frag_end - job->sb_frag_start;
    if (frag_dur <= 0.0)
        frag_dur = (double)total_tiles;
    double tile_dur = frag_dur / (double)total_tiles;
    int idx = (int)floor((job->target_pts - job->sb_frag_start) / fmax(tile_dur, 0.01));
    if (idx < 0)
        idx = 0;
    if (idx >= total_tiles)
        idx = total_tiles - 1;
    int row = idx / job->sb_cols;
    int col = idx % job->sb_cols;

    // 1. Check decoded sprite sheet cache
    mp_mutex_lock(&sp->lock);
    struct sheet_cache_entry *cached = sheet_lookup_locked(sp, job->sb_url);
    if (cached) {
        int tw = job->sb_tile_w > 0 ? job->sb_tile_w : (cached->w / job->sb_cols);
        int th = job->sb_tile_h > 0 ? job->sb_tile_h : (cached->h / job->sb_rows);
        uint8_t *bgra = crop_sheet_to_bordered_bgra(&sp->sws_ctx, cached, row, col, tw, th,
                                                    job->w, job->h, out_bw, out_bh, out_stride);
        mp_mutex_unlock(&sp->lock);
        if (bgra) {
            *out_bgra = bgra;
            return true;
        }
        return false;
    }
    mp_mutex_unlock(&sp->lock);

    // 2. Fetch sprite sheet via mpv-net (pooled HTTP/2 + proxy)
    MpvNetOpenOpts open_opts = {
        .url = job->sb_url,
        .user_agent = job->net.user_agent,
        .referer = job->net.referer,
        .custom_headers = job->net.custom_headers,
        .http_proxy = job->net.http_proxy,
        .timeout_secs = job->net.timeout_secs > 0.0 ? job->net.timeout_secs : 6.0,
        .tls_verify = job->net.tls_verify,
        .stall_timeout_secs = 5.0,
        .disk_cache_mode = 1,
        .cookie_header = job->net.cookie_header,
        .no_proxy = job->net.no_proxy,
        .proxy_http1_only = job->net.proxy_http1_only,
    };

    uint8_t *img_bytes = NULL;
    size_t img_len = 0;
    if (!mpv_net_fetch_bytes(&open_opts, -1, -1, 6 * 1024 * 1024,
                             &sp->job_cancel, &img_bytes, &img_len))
        return false;

    if (!img_bytes || img_len < 16 || sp->job_cancel ||
        atomic_load_explicit(&sp->latest_gen, memory_order_acquire) != job->gen) {
        mpv_net_free_bytes(img_bytes, img_len);
        return false;
    }

    enum AVCodecID cid = detect_image_codec(img_bytes, img_len);
    const AVCodec *codec = cid != AV_CODEC_ID_NONE ? avcodec_find_decoder(cid) : NULL;
    if (!codec) {
        mpv_net_free_bytes(img_bytes, img_len);
        return false;
    }

    AVCodecContext *dec = avcodec_alloc_context3(codec);
    AVPacket *pkt = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    if (!dec || !pkt || !frame) {
        avcodec_free_context(&dec);
        av_packet_free(&pkt);
        av_frame_free(&frame);
        mpv_net_free_bytes(img_bytes, img_len);
        return false;
    }

    dec->thread_count = 2;
    bool decoded = false;
    if (avcodec_open2(dec, codec, NULL) >= 0 && av_new_packet(pkt, (int)img_len) >= 0) {
        memcpy(pkt->data, img_bytes, img_len);
        decoded = decode_single_packet(dec, pkt, frame);
    }

    mpv_net_free_bytes(img_bytes, img_len);
    av_packet_free(&pkt);
    avcodec_free_context(&dec);

    if (!decoded) {
        av_frame_free(&frame);
        return false;
    }

    // Convert full sprite sheet ONCE to BGRA so arbitrary grid crops never hit chroma subsampling bugs
    int sw = frame->width;
    int sh = frame->height;
    int sstride = sw * 4;
    uint8_t *sheet_bgra = malloc((size_t)sstride * (size_t)sh);
    if (!sheet_bgra) {
        av_frame_free(&frame);
        return false;
    }

    struct SwsContext *sws = sws_getCachedContext(
        sp->sws_ctx, sw, sh, (enum AVPixelFormat)frame->format,
        sw, sh, AV_PIX_FMT_BGRA, SWS_BILINEAR, NULL, NULL, NULL);
    if (!sws) {
        free(sheet_bgra);
        av_frame_free(&frame);
        return false;
    }
    sp->sws_ctx = sws;

    const uint8_t *src_slices[4] = { frame->data[0], frame->data[1], frame->data[2], frame->data[3] };
    uint8_t *dst_slices[4] = { sheet_bgra, NULL, NULL, NULL };
    int dst_strides[4] = { sstride, 0, 0, 0 };
    sws_scale(sws, src_slices, frame->linesize, 0, sh, dst_slices, dst_strides);
    av_frame_free(&frame);

    int tw = job->sb_tile_w > 0 ? job->sb_tile_w : (sw / job->sb_cols);
    int th = job->sb_tile_h > 0 ? job->sb_tile_h : (sh / job->sb_rows);

    mp_mutex_lock(&sp->lock);
    const struct sheet_cache_entry *inserted =
        sheet_insert_locked(sp, job->sb_url, sw, sh, sstride, sheet_bgra);
    uint8_t *tile = crop_sheet_to_bordered_bgra(&sp->sws_ctx, inserted, row, col, tw, th,
                                                job->w, job->h, out_bw, out_bh, out_stride);
    mp_mutex_unlock(&sp->lock);

    if (!tile)
        return false;
    *out_bgra = tile;
    return true;
}

static int tier3_interrupt_cb(void *opaque)
{
    const volatile uint8_t *cancel = opaque;
    return (cancel && *cancel != 0) ? 1 : 0;
}

static int tier3_avio_read(void *opaque, uint8_t *buf, int buf_size)
{
    struct tier3_avio_ctx *io = opaque;
    if (!io || !io->net || (io->cancel_flag && *io->cancel_flag))
        return AVERROR_EXIT;
    int64_t r = mpv_net_stream_read(io->net, buf, (size_t)buf_size);
    if (r > 0) {
        io->pos += r;
        return (int)r;
    }
    if (r == 0)
        return AVERROR_EOF;
    return AVERROR(EIO);
}

static int64_t tier3_avio_seek(void *opaque, int64_t offset, int whence)
{
    struct tier3_avio_ctx *io = opaque;
    if (!io || !io->net || (io->cancel_flag && *io->cancel_flag))
        return AVERROR_EXIT;
    if (whence == AVSEEK_SIZE) {
        int64_t sz = mpv_net_stream_size(io->net);
        io->size = sz;
        return sz >= 0 ? sz : AVERROR(ENOSYS);
    }
    int64_t target = -1;
    if (whence == SEEK_SET) {
        target = offset;
    } else if (whence == SEEK_CUR) {
        target = io->pos + offset;
    } else if (whence == SEEK_END) {
        int64_t sz = io->size >= 0 ? io->size : mpv_net_stream_size(io->net);
        if (sz < 0)
            return AVERROR(ENOSYS);
        io->size = sz;
        target = sz + offset;
    }
    if (target < 0)
        return AVERROR(EINVAL);
    int64_t s = mpv_net_stream_seek(io->net, (uint64_t)target);
    if (s < 0)
        return AVERROR(EIO);
    io->pos = s;
    return s;
}

static bool worker_ensure_tier3_open(struct seek_preview_ctx *sp,
                                     const struct preview_job *job,
                                     bool is_remote,
                                     bool *out_remote_unseekable)
{
    *out_remote_unseekable = false;
    if (sp->tier3_fmt && sp->tier3_dec && sp->tier3_url &&
        strcmp(sp->tier3_url, job->media_url) == 0 &&
        sp->tier3_is_remote == is_remote)
        return true;

    worker_close_tier3(sp);

    AVFormatContext *fmt = avformat_alloc_context();
    if (!fmt)
        return false;
    fmt->interrupt_callback.callback = tier3_interrupt_cb;
    fmt->interrupt_callback.opaque = (void *)&sp->job_cancel;
    fmt->flags |= AVFMT_FLAG_FAST_SEEK;

    const char *open_path = job->media_url;
    if (is_remote) {
        MpvNetOpenOpts open_opts = {
            .url = job->media_url,
            .user_agent = job->net.user_agent,
            .referer = job->net.referer,
            .custom_headers = job->net.custom_headers,
            .http_proxy = job->net.http_proxy,
            .timeout_secs = job->net.timeout_secs > 0.0 ? job->net.timeout_secs : 5.0,
            .tls_verify = job->net.tls_verify,
            .concurrency = 1,
            .chunk_size = 131072,
            .max_cache_bytes = 2 * 1024 * 1024,
            .prefetch_tail = true,
            .stall_timeout_secs = 4.0,
            .disk_cache_mode = 1, // off: no temp files for hover preview
            .cookie_header = job->net.cookie_header,
            .no_proxy = job->net.no_proxy,
            .proxy_http1_only = job->net.proxy_http1_only,
        };
        MpvNetStream *ns = mpv_net_stream_open(&open_opts);
        if (!ns) {
            avformat_free_context(fmt);
            return false;
        }
        if (!mpv_net_stream_is_seekable(ns)) {
            mpv_net_stream_close(ns);
            avformat_free_context(fmt);
            *out_remote_unseekable = true;
            return false;
        }
        mp_mutex_lock(&sp->lock);
        sp->active_tier3_net = ns;
        mp_mutex_unlock(&sp->lock);
        const int avio_buf_size = 32768;
        uint8_t *avio_buf = av_malloc(avio_buf_size);
        if (!avio_buf) {
            mp_mutex_lock(&sp->lock);
            sp->active_tier3_net = NULL;
            mp_mutex_unlock(&sp->lock);
            mpv_net_stream_close(ns);
            avformat_free_context(fmt);
            return false;
        }
        sp->tier3_io = (struct tier3_avio_ctx){
            .net = ns,
            .pos = 0,
            .size = mpv_net_stream_size(ns),
            .cancel_flag = &sp->job_cancel,
        };
        AVIOContext *pb = avio_alloc_context(avio_buf, avio_buf_size, 0,
                                             &sp->tier3_io, tier3_avio_read,
                                             NULL, tier3_avio_seek);
        if (!pb) {
            av_free(avio_buf);
            mp_mutex_lock(&sp->lock);
            sp->active_tier3_net = NULL;
            mp_mutex_unlock(&sp->lock);
            mpv_net_stream_close(ns);
            memset(&sp->tier3_io, 0, sizeof(sp->tier3_io));
            avformat_free_context(fmt);
            return false;
        }
        sp->tier3_avio = pb;
        fmt->pb = pb;
        open_path = NULL;
    } else if (bstr_case_startswith(bstr0(job->media_url), bstr0("file://"))) {
        open_path = job->media_url + 7;
    }

    if (avformat_open_input(&fmt, open_path, NULL, NULL) < 0) {
        if (sp->tier3_avio) {
            av_freep(&sp->tier3_avio->buffer);
            avio_context_free(&sp->tier3_avio);
        }
        if (sp->tier3_io.net) {
            mp_mutex_lock(&sp->lock);
            sp->active_tier3_net = NULL;
            mp_mutex_unlock(&sp->lock);
            mpv_net_stream_close(sp->tier3_io.net);
            memset(&sp->tier3_io, 0, sizeof(sp->tier3_io));
        }
        return false;
    }

    // Minimal stream info lookup without buffering whole streams
    fmt->probesize = is_remote ? 262144 : 1048576;
    fmt->max_analyze_duration = AV_TIME_BASE / 2;
    if (avformat_find_stream_info(fmt, NULL) < 0) {
        sp->tier3_fmt = fmt;
        sp->tier3_is_remote = is_remote;
        worker_close_tier3(sp);
        return false;
    }

    int vidx = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (vidx < 0) {
        sp->tier3_fmt = fmt;
        sp->tier3_is_remote = is_remote;
        worker_close_tier3(sp);
        return false;
    }

    for (unsigned i = 0; i < fmt->nb_streams; i++) {
        if ((int)i != vidx)
            fmt->streams[i]->discard = AVDISCARD_ALL;
    }

    AVStream *st = fmt->streams[vidx];
    const AVCodec *codec = avcodec_find_decoder(st->codecpar->codec_id);
    if (!codec) {
        sp->tier3_fmt = fmt;
        sp->tier3_is_remote = is_remote;
        worker_close_tier3(sp);
        return false;
    }

    AVCodecContext *dec = avcodec_alloc_context3(codec);
    if (!dec || avcodec_parameters_to_context(dec, st->codecpar) < 0) {
        avcodec_free_context(&dec);
        sp->tier3_fmt = fmt;
        sp->tier3_is_remote = is_remote;
        worker_close_tier3(sp);
        return false;
    }

    dec->thread_count = 2;
    dec->skip_frame = AVDISCARD_NONKEY;
    dec->skip_loop_filter = AVDISCARD_ALL;
    dec->skip_idct = AVDISCARD_NONKEY;
    dec->flags2 |= AV_CODEC_FLAG2_FAST;

    if (avcodec_open2(dec, codec, NULL) < 0) {
        avcodec_free_context(&dec);
        sp->tier3_fmt = fmt;
        sp->tier3_is_remote = is_remote;
        worker_close_tier3(sp);
        return false;
    }

    sp->tier3_fmt = fmt;
    sp->tier3_dec = dec;
    sp->tier3_vstream = vidx;
    sp->tier3_is_remote = is_remote;
    sp->tier3_url = strdup(job->media_url);
    return true;
}

static bool worker_run_tier3(struct seek_preview_ctx *sp, struct preview_job *job,
                             bool is_remote,
                             uint8_t **out_bgra, int *out_bw, int *out_bh, int *out_stride,
                             double *out_kf_pts, bool *out_remote_unseekable)
{
    if (!job->media_url)
        return false;

    if (!worker_ensure_tier3_open(sp, job, is_remote, out_remote_unseekable))
        return false;

    AVFormatContext *fmt = sp->tier3_fmt;
    AVCodecContext *dec = sp->tier3_dec;
    AVStream *st = fmt->streams[sp->tier3_vstream];

    double rel_pts = job->target_pts;
    int64_t seek_ts;
    if (st->time_base.num > 0 && st->time_base.den > 0) {
        seek_ts = av_rescale_q((int64_t)(rel_pts * (double)AV_TIME_BASE),
                               AV_TIME_BASE_Q, st->time_base);
        if (st->start_time != AV_NOPTS_VALUE)
            seek_ts += st->start_time;
    } else {
        seek_ts = (int64_t)(rel_pts * (double)AV_TIME_BASE);
    }

    avcodec_flush_buffers(dec);
    if (av_seek_frame(fmt, st->index, seek_ts, AVSEEK_FLAG_BACKWARD) < 0)
        return false;

    AVPacket *pkt = av_packet_alloc();
    AVFrame *frame = av_frame_alloc();
    if (!pkt || !frame) {
        av_packet_free(&pkt);
        av_frame_free(&frame);
        return false;
    }

    bool ok = false;
    for (int iter = 0; iter < SEEK_PREVIEW_MAX_PKTS; iter++) {
        if (sp->job_cancel ||
            atomic_load_explicit(&sp->latest_gen, memory_order_acquire) != job->gen)
            break;

        int rr = av_read_frame(fmt, pkt);
        if (rr < 0)
            break;

        if (pkt->stream_index != sp->tier3_vstream ||
            !(pkt->flags & AV_PKT_FLAG_KEY)) {
            av_packet_unref(pkt);
            continue;
        }

        if (pkt->pts != AV_NOPTS_VALUE && st->time_base.den > 0) {
            int64_t adj = (st->start_time != AV_NOPTS_VALUE)
                              ? (pkt->pts - st->start_time)
                              : pkt->pts;
            *out_kf_pts = (double)adj * av_q2d(st->time_base);
        }

        if (decode_single_packet(dec, pkt, frame)) {
            uint8_t *bgra = bgra_from_avframe(&sp->sws_ctx, frame, job->w, job->h,
                                              out_bw, out_bh, out_stride);
            if (bgra) {
                *out_bgra = bgra;
                ok = true;
            }
        }
        av_packet_unref(pkt);
        break;
    }

    av_packet_free(&pkt);
    av_frame_free(&frame);
    return ok;
}

static MP_THREAD_VOID preview_worker(void *arg)
{
    struct seek_preview_ctx *sp = arg;
    mp_thread_set_name("seek-preview");

    for (;;) {
        struct preview_job job = {0};

        mp_mutex_lock(&sp->lock);
        while (!sp->shutdown && !sp->has_pending) {
            int rc = mp_cond_timedwait(&sp->cond, &sp->lock, SEEK_PREVIEW_IDLE_CLOSE_NS);
            if (rc == ETIMEDOUT && !sp->has_pending && !sp->shutdown) {
                mp_mutex_unlock(&sp->lock);
                worker_close_tier2(sp);
                worker_close_tier3(sp);
                mp_mutex_lock(&sp->lock);
                // Re-wait indefinitely after closing idle resources
                while (!sp->shutdown && !sp->has_pending)
                    mp_cond_wait(&sp->cond, &sp->lock);
            }
        }
        if (sp->shutdown) {
            mp_mutex_unlock(&sp->lock);
            break;
        }
        job = sp->pending;
        memset(&sp->pending, 0, sizeof(sp->pending));
        sp->has_pending = false;
        sp->job_cancel = (job.gen != sp->req_gen) ? 1 : 0;
        mp_mutex_unlock(&sp->lock);

        if (sp->worker_file_gen != job.file_gen) {
            worker_close_tier2(sp);
            worker_close_tier3(sp);
            if (sp->sws_ctx) {
                sws_freeContext(sp->sws_ctx);
                sp->sws_ctx = NULL;
            }
            sp->worker_file_gen = job.file_gen;
        }

        if (job.kind == JOB_NONE || sp->job_cancel ||
            atomic_load_explicit(&sp->latest_gen, memory_order_acquire) != job.gen) {
            preview_job_clear(&job);
            continue;
        }

        uint8_t *bgra = NULL;
        int bw = 0, bh = 0, stride = 0;
        double kf_pts = job.kf_pts;
        const char *source = "none";
        bool ok = false;
        bool remote_unseekable = false;

        switch (job.kind) {
        case JOB_DEMUX_PACKET:
            ok = worker_run_tier2(sp, &job, &bgra, &bw, &bh, &stride);
            source = "demux-cache";
            break;
        case JOB_STORYBOARD_FETCH:
            ok = worker_run_tier1(sp, &job, &bgra, &bw, &bh, &stride);
            source = "storyboard";
            break;
        case JOB_TIER3_LOCAL:
            ok = worker_run_tier3(sp, &job, false, &bgra, &bw, &bh, &stride,
                                  &kf_pts, &remote_unseekable);
            source = "local";
            break;
        case JOB_TIER3_REMOTE:
            ok = worker_run_tier3(sp, &job, true, &bgra, &bw, &bh, &stride,
                                  &kf_pts, &remote_unseekable);
            source = "remote";
            break;
        default:
            break;
        }

        mp_mutex_lock(&sp->lock);
        if (remote_unseekable && sp->file_gen == job.file_gen)
            sp->remote_unsupported = true;

        bool publish = ok && bgra && !sp->shutdown && sp->visible &&
                       sp->file_gen == job.file_gen && sp->req_gen == job.gen;
        if (publish) {
            if (sp->has_ready_payload)
                free(sp->ready.bgra);
            sp->ready = (struct ready_tile){
                .gen = job.gen,
                .file_gen = job.file_gen,
                .req_pts = job.target_pts,
                .kf_pts = kf_pts,
                .tol_secs = job.tol_secs,
                .x = job.x,
                .y = job.y,
                .w = job.w,
                .h = job.h,
                .bw = bw,
                .bh = bh,
                .stride = stride,
                .bgra = bgra,
                .source = source,
            };
            sp->has_ready_payload = true;
            atomic_store_explicit(&sp->has_ready, true, memory_order_release);
            mp_wakeup_core(sp->mpctx);
        } else {
            free(bgra);
        }
        mp_mutex_unlock(&sp->lock);

        preview_job_clear(&job);
    }

    worker_close_tier2(sp);
    worker_close_tier3(sp);
    if (sp->sws_ctx) {
        sws_freeContext(sp->sws_ctx);
        sp->sws_ctx = NULL;
    }
    MP_THREAD_RETURN();
}

static struct seek_preview_ctx *ensure_ctx(struct MPContext *mpctx)
{
    if (!mpctx)
        return NULL;
    if (mpctx->seek_preview)
        return mpctx->seek_preview;

    struct seek_preview_ctx *sp = calloc(1, sizeof(*sp));
    if (!sp)
        return NULL;
    sp->mpctx = mpctx;
    sp->last_source = "none";
    sp->tier3_vstream = -1;
    atomic_init(&sp->latest_gen, 0);
    atomic_init(&sp->has_ready, false);
    mp_mutex_init(&sp->lock);
    mp_cond_init(&sp->cond);

    int cap = 128;
    if (mpctx->opts && mpctx->opts->seek_preview_opts)
        cap = mpctx->opts->seek_preview_opts->cache_tiles;
    sp->cap_tiles = MPCLAMP(cap, 8, 512);
    mpctx->seek_preview = sp;
    return sp;
}

static void enqueue_job(struct seek_preview_ctx *sp, struct preview_job *job)
{
    mp_mutex_lock(&sp->lock);
    if (!sp->worker_started) {
        if (mp_thread_create(&sp->worker, preview_worker, sp) == 0) {
            sp->worker_started = true;
        } else {
            mp_mutex_unlock(&sp->lock);
            preview_job_clear(job);
            return;
        }
    }
    if (sp->has_pending)
        preview_job_clear(&sp->pending);
    sp->pending = *job;
    memset(job, 0, sizeof(*job));
    sp->has_pending = true;
    sp->job_cancel = 1;
    mp_cond_signal(&sp->cond);
    mp_mutex_unlock(&sp->lock);
}

static struct track *find_active_video_track(struct MPContext *mpctx)
{
    for (int i = 0; i < mpctx->num_tracks; i++) {
        struct track *t = mpctx->tracks[i];
        if (t && t->selected && t->type == STREAM_VIDEO && t->stream)
            return t;
    }
    for (int i = 0; i < mpctx->num_tracks; i++) {
        struct track *t = mpctx->tracks[i];
        if (t && t->type == STREAM_VIDEO && t->stream && !t->attached_picture)
            return t;
    }
    return NULL;
}

static const struct storyboard_frag *find_storyboard_frag(struct seek_preview_ctx *sp,
                                                          double pts,
                                                          double *out_tile_tol)
{
    if (!sp->frags || sp->num_frags <= 0)
        return NULL;
    for (int i = 0; i < sp->num_frags; i++) {
        const struct storyboard_frag *f = &sp->frags[i];
        if (pts >= f->start_pts - 0.05 && (pts <= f->end_pts + 0.05 || i == sp->num_frags - 1)) {
            int ntiles = MPMIN(1000, MPMAX(1, f->rows * f->cols));
            double span = f->end_pts - f->start_pts;
            double td = span > 0.0 ? (span / (double)ntiles) : 1.0;
            *out_tile_tol = fmax(0.25, td * 0.55);
            return f;
        }
    }
    return NULL;
}

void seek_preview_storyboard_clear(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    if (!sp)
        return;
    for (int i = 0; i < sp->num_frags; i++)
        free(sp->frags[i].url);
    free(sp->frags);
    sp->frags = NULL;
    sp->num_frags = 0;
    sp->frag_cursor_pts = 0.0;
}

void seek_preview_storyboard_add(struct MPContext *mpctx, const char *url,
                                 double duration, int rows, int cols,
                                 int tile_w, int tile_h)
{
    if (!mpctx || !url || !url[0] || rows <= 0 || cols <= 0)
        return;
    struct seek_preview_ctx *sp = ensure_ctx(mpctx);
    if (!sp)
        return;

    int n = sp->num_frags;
    struct storyboard_frag *arr = realloc(sp->frags, (size_t)(n + 1) * sizeof(*arr));
    if (!arr)
        return;
    sp->frags = arr;

    double start = sp->frag_cursor_pts;
    double dur = duration > 0.0 ? duration : (double)(rows * cols);
    double end = start + dur;
    sp->frag_cursor_pts = end;

    sp->frags[n] = (struct storyboard_frag){
        .url = strdup(url),
        .start_pts = start,
        .end_pts = end,
        .rows = rows,
        .cols = cols,
        .tile_w = tile_w,
        .tile_h = tile_h,
    };
    sp->num_frags = n + 1;
}

void seek_preview_show(struct MPContext *mpctx, double pts,
                       int x, int y, int w, int h, bool external)
{
    if (!mpctx || !mpctx->opts || !mpctx->opts->seek_preview_opts)
        return;
    struct seek_preview_opts *opts = mpctx->opts->seek_preview_opts;
    if (opts->mode == SEEK_PREVIEW_NO) {
        seek_preview_hide(mpctx);
        return;
    }

    struct seek_preview_ctx *sp = ensure_ctx(mpctx);
    if (!sp)
        return;

    // Sync cache capacity if option changed at runtime
    int desired_cap = MPCLAMP(opts->cache_tiles, 8, 512);
    if (desired_cap != sp->cap_tiles) {
        for (int i = 0; i < sp->num_tiles; i++)
            free_tile_entry(&sp->tiles[i]);
        free(sp->tiles);
        sp->tiles = NULL;
        sp->num_tiles = 0;
        sp->cap_tiles = desired_cap;
    }

    if (sp->external_output != external) {
        if (sp->active && !sp->external_output)
            mp_set_internal_overlay(mpctx, MP_INTERNAL_OVERLAY_SEEK_PREVIEW,
                                    NULL, 0, 0, 0, 0);
        sp->external_output = external;
    }

    if (pts < 0.0 || !isfinite(pts))
        pts = 0.0;

    int max_dim = MPCLAMP(opts->size, 64, 640);
    if (w <= 0 || h <= 0) {
        w = max_dim;
        h = (max_dim * 9) / 16;
    }
    if (w > max_dim || h > max_dim) {
        double sc = (double)max_dim / (double)MPMAX(w, h);
        w = MPMAX(16, (int)(w * sc + 0.5));
        h = MPMAX(16, (int)(h * sc + 0.5));
    }
    w = MPCLAMP(w, 16, 640);
    h = MPCLAMP(h, 16, 640);

    // Advance generation and mark visible
    mp_mutex_lock(&sp->lock);
    uint64_t gen = ++sp->req_gen;
    uint64_t file_gen = sp->file_gen;
    sp->visible = true;
    atomic_store_explicit(&sp->latest_gen, gen, memory_order_release);
    sp->job_cancel = 1;
    if (sp->has_pending) {
        preview_job_clear(&sp->pending);
        sp->has_pending = false;
    }
    if (sp->has_ready_payload) {
        free(sp->ready.bgra);
        memset(&sp->ready, 0, sizeof(sp->ready));
        sp->has_ready_payload = false;
    }
    atomic_store_explicit(&sp->has_ready, false, memory_order_release);
    mp_mutex_unlock(&sp->lock);

    // 1. Check Tier 0 LRU tile cache (0 ms, 0 I/O)
    struct tile_cache_entry *cached = tier0_lookup(sp, pts, MP_NOPTS_VALUE, w, h);
    if (cached) {
        apply_overlay_buffer(sp, cached->bgra, cached->bw, cached->bh,
                             cached->stride, x, y, "cache", pts);
        return;
    }

    struct track *vtrack = find_active_video_track(mpctx);
    bool is_static_img = vtrack && (vtrack->image || vtrack->attached_picture ||
                                    (vtrack->stream && vtrack->stream->still_image));

    // 2. Check Tier 1 Storyboard (cached sheet or async HTTP fetch)
    double sb_tol = 0.75;
    const struct storyboard_frag *sb = find_storyboard_frag(sp, pts, &sb_tol);
    if (sb && opts->mode != SEEK_PREVIEW_LOCAL && opts->mode != SEEK_PREVIEW_CACHED) {
        int total_tiles = MPMAX(1, sb->rows * sb->cols);
        double frag_dur = fmax(0.01, sb->end_pts - sb->start_pts);
        double tile_dur = frag_dur / (double)total_tiles;
        int idx = (int)floor((pts - sb->start_pts) / tile_dur);
        idx = MPCLAMP(idx, 0, total_tiles - 1);
        int row = idx / sb->cols;
        int col = idx % sb->cols;
        double tile_center = sb->start_pts + ((double)idx + 0.5) * tile_dur;

        mp_mutex_lock(&sp->lock);
        struct sheet_cache_entry *sheet = sheet_lookup_locked(sp, sb->url);
        if (sheet) {
            int tw = sb->tile_w > 0 ? sb->tile_w : (sheet->w / sb->cols);
            int th = sb->tile_h > 0 ? sb->tile_h : (sheet->h / sb->rows);
            int bw = 0, bh = 0, bstride = 0;
            uint8_t *bgra = crop_sheet_to_bordered_bgra(&sp->main_sws_ctx, sheet, row, col, tw, th,
                                                        w, h, &bw, &bh, &bstride);
            mp_mutex_unlock(&sp->lock);
            if (bgra) {
                apply_overlay_buffer(sp, bgra, bw, bh, bstride, x, y, "storyboard", pts);
                tier0_insert(sp, tile_center, MP_NOPTS_VALUE, sb_tol,
                             w, h, bw, bh, bstride, bgra, "storyboard");
                return;
            }
        } else {
            mp_mutex_unlock(&sp->lock);
        }

        if (opts->network_mode != SEEK_PREVIEW_NET_NO &&
            opts->network_mode != SEEK_PREVIEW_NET_CACHED &&
            is_http_or_https(sb->url))
        {
            struct preview_job job = {
                .kind = JOB_STORYBOARD_FETCH,
                .gen = gen,
                .file_gen = file_gen,
                .target_pts = pts,
                .kf_pts = MP_NOPTS_VALUE,
                .tol_secs = sb_tol,
                .x = x, .y = y, .w = w, .h = h,
                .sb_url = strdup(sb->url),
                .sb_frag_start = sb->start_pts,
                .sb_frag_end = sb->end_pts,
                .sb_rows = sb->rows,
                .sb_cols = sb->cols,
                .sb_tile_w = sb->tile_w,
                .sb_tile_h = sb->tile_h,
                .net = snapshot_net_opts(mpctx, sb->url),
            };
            enqueue_job(sp, &job);
            return;
        }
    }

    if (opts->mode == SEEK_PREVIEW_STORYBOARD)
        return;

    if (!vtrack || is_static_img)
        return;

    // 3. Check Tier 2 Zero-I/O Demuxer Packet Cache
    if (mpctx->demuxer) {
        AVPacket *avpkt = NULL;
        AVCodecParameters *par = NULL;
        double kf_pts = MP_NOPTS_VALUE;
        if (demux_copy_cached_keyframe(mpctx->demuxer, vtrack->stream, pts,
                                       &avpkt, &par, &kf_pts))
        {
            struct tile_cache_entry *kf_hit = tier0_lookup(sp, pts, kf_pts, w, h);
            if (kf_hit) {
                av_packet_free(&avpkt);
                avcodec_parameters_free(&par);
                apply_overlay_buffer(sp, kf_hit->bgra, kf_hit->bw, kf_hit->bh,
                                     kf_hit->stride, x, y, "cache", pts);
                return;
            }

            struct preview_job job = {
                .kind = JOB_DEMUX_PACKET,
                .gen = gen,
                .file_gen = file_gen,
                .target_pts = pts,
                .kf_pts = kf_pts,
                .tol_secs = 0.75,
                .x = x, .y = y, .w = w, .h = h,
                .avpkt = avpkt,
                .codecpar = par,
            };
            enqueue_job(sp, &job);
            return;
        }
    }

    if (opts->mode == SEEK_PREVIEW_CACHED)
        return;

    // 4. Tier 3 Background Keyframe Worker (unbuffered local or sparse remote HTTP)
    const char *url = mpctx->filename;
    if (has_unsupported_scheme(url))
        return;

    bool is_remote = is_http_or_https(url);
    if (is_remote) {
        if (opts->mode != SEEK_PREVIEW_AUTO ||
            opts->network_mode != SEEK_PREVIEW_NET_AUTO ||
            sp->remote_unsupported ||
            is_manifest_path(url))
            return;

        // Protect active playback: skip remote hover fetches while buffering or low buffer
        if (mpctx->paused_for_cache)
            return;
        if (!mpctx->opts->pause && mpctx->demuxer) {
            struct demux_reader_state rs = {0};
            demux_get_reader_state(mpctx->demuxer, &rs);
            double fw = 0.0;
            if (rs.ts_info.end != MP_NOPTS_VALUE && rs.ts_info.reader != MP_NOPTS_VALUE)
                fw = rs.ts_info.end - rs.ts_info.reader;
            if (!rs.eof_cached && fw < 5.0)
                return;
        }
    }

    struct preview_job job = {
        .kind = is_remote ? JOB_TIER3_REMOTE : JOB_TIER3_LOCAL,
        .gen = gen,
        .file_gen = file_gen,
        .target_pts = pts,
        .kf_pts = MP_NOPTS_VALUE,
        .tol_secs = 0.75,
        .x = x, .y = y, .w = w, .h = h,
        .media_url = strdup(url),
    };
    if (is_remote)
        job.net = snapshot_net_opts(mpctx, url);
    enqueue_job(sp, &job);
}

void seek_preview_hide(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    if (!sp)
        return;

    mp_mutex_lock(&sp->lock);
    uint64_t gen = ++sp->req_gen;
    sp->visible = false;
    atomic_store_explicit(&sp->latest_gen, gen, memory_order_release);
    sp->job_cancel = 1;
    if (sp->has_pending) {
        preview_job_clear(&sp->pending);
        sp->has_pending = false;
    }
    if (sp->has_ready_payload) {
        free(sp->ready.bgra);
        memset(&sp->ready, 0, sizeof(sp->ready));
        sp->has_ready_payload = false;
    }
    atomic_store_explicit(&sp->has_ready, false, memory_order_release);
    mp_mutex_unlock(&sp->lock);

    if (sp->active) {
        if (!sp->external_output)
            mp_set_internal_overlay(mpctx, MP_INTERNAL_OVERLAY_SEEK_PREVIEW,
                                    NULL, 0, 0, 0, 0);
        sp->active = false;
        sp->last_source = "none";
    }
}

bool seek_preview_copy_frame(struct MPContext *mpctx, void *talloc_ctx,
                             uint8_t **data, int *w, int *h, int *stride,
                             double *pts, const char **source)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    if (!sp || !sp->frame_data || sp->frame_w <= 0 || sp->frame_h <= 0)
        return false;
    size_t n = (size_t)sp->frame_stride * (size_t)sp->frame_h;
    uint8_t *copy = talloc_size(talloc_ctx, n);
    if (!copy)
        return false;
    memcpy(copy, sp->frame_data, n);
    *data = copy;
    *w = sp->frame_w;
    *h = sp->frame_h;
    *stride = sp->frame_stride;
    *pts = sp->frame_pts;
    *source = sp->frame_source ? sp->frame_source : "none";
    return true;
}

int64_t seek_preview_get_serial(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    return sp ? sp->frame_serial : 0;
}

void seek_preview_poll(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    if (!sp || !atomic_load_explicit(&sp->has_ready, memory_order_acquire))
        return;

    struct ready_tile tile = {0};
    bool valid = false;

    mp_mutex_lock(&sp->lock);
    if (sp->has_ready_payload) {
        tile = sp->ready;
        memset(&sp->ready, 0, sizeof(sp->ready));
        sp->has_ready_payload = false;
        valid = sp->visible && tile.bgra &&
                tile.file_gen == sp->file_gen &&
                tile.gen == sp->req_gen;
    }
    atomic_store_explicit(&sp->has_ready, false, memory_order_release);
    mp_mutex_unlock(&sp->lock);

    if (!valid) {
        free(tile.bgra);
        return;
    }

    apply_overlay_buffer(sp, tile.bgra, tile.bw, tile.bh, tile.stride,
                         tile.x, tile.y, tile.source, tile.req_pts);
    tier0_insert(sp, tile.req_pts, tile.kf_pts, tile.tol_secs,
                 tile.w, tile.h, tile.bw, tile.bh, tile.stride,
                 tile.bgra, tile.source);
}

void seek_preview_reset(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    if (!sp)
        return;

    mp_mutex_lock(&sp->lock);
    uint64_t gen = ++sp->req_gen;
    sp->file_gen++;
    sp->visible = false;
    sp->remote_unsupported = false;
    atomic_store_explicit(&sp->latest_gen, gen, memory_order_release);
    sp->job_cancel = 1;
    if (sp->has_pending) {
        preview_job_clear(&sp->pending);
        sp->has_pending = false;
    }
    if (sp->has_ready_payload) {
        free(sp->ready.bgra);
        memset(&sp->ready, 0, sizeof(sp->ready));
        sp->has_ready_payload = false;
    }
    atomic_store_explicit(&sp->has_ready, false, memory_order_release);
    if (sp->active_tier3_net)
        mpv_net_stream_cancel(sp->active_tier3_net);
    for (int i = 0; i < SEEK_PREVIEW_SHEET_CACHE; i++)
        free_sheet_entry(&sp->sheets[i]);
    mp_cond_signal(&sp->cond);
    mp_mutex_unlock(&sp->lock);

    for (int i = 0; i < sp->num_tiles; i++)
        free_tile_entry(&sp->tiles[i]);
    sp->num_tiles = 0;

    seek_preview_storyboard_clear(mpctx);

    free(sp->frame_data);
    sp->frame_data = NULL;
    sp->frame_w = sp->frame_h = sp->frame_stride = 0;

    if (sp->active) {
        if (!sp->external_output)
            mp_set_internal_overlay(mpctx, MP_INTERNAL_OVERLAY_SEEK_PREVIEW,
                                    NULL, 0, 0, 0, 0);
        sp->active = false;
        sp->last_source = "none";
    }
}

void seek_preview_destroy(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    if (!sp)
        return;

    bool join = false;
    mp_thread worker = {0};

    mp_mutex_lock(&sp->lock);
    sp->shutdown = true;
    sp->visible = false;
    uint64_t gen = ++sp->req_gen;
    atomic_store_explicit(&sp->latest_gen, gen, memory_order_release);
    sp->job_cancel = 1;
    if (sp->has_pending) {
        preview_job_clear(&sp->pending);
        sp->has_pending = false;
    }
    if (sp->has_ready_payload) {
        free(sp->ready.bgra);
        memset(&sp->ready, 0, sizeof(sp->ready));
        sp->has_ready_payload = false;
    }
    join = sp->worker_started;
    worker = sp->worker;
    if (sp->active_tier3_net)
        mpv_net_stream_cancel(sp->active_tier3_net);
    mp_cond_broadcast(&sp->cond);
    mp_mutex_unlock(&sp->lock);

    if (join)
        mp_thread_join(worker);

    for (int i = 0; i < sp->num_tiles; i++)
        free_tile_entry(&sp->tiles[i]);
    free(sp->tiles);
    for (int i = 0; i < SEEK_PREVIEW_SHEET_CACHE; i++)
        free_sheet_entry(&sp->sheets[i]);
    seek_preview_storyboard_clear(mpctx);
    free(sp->frame_data);

    if (sp->main_sws_ctx)
        sws_freeContext(sp->main_sws_ctx);

    mp_cond_destroy(&sp->cond);
    mp_mutex_destroy(&sp->lock);
    free(sp);
    mpctx->seek_preview = NULL;
}

bool seek_preview_is_active(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    return sp ? sp->active : false;
}

const char *seek_preview_get_source(struct MPContext *mpctx)
{
    struct seek_preview_ctx *sp = mpctx ? mpctx->seek_preview : NULL;
    return (sp && sp->last_source) ? sp->last_source : "none";
}
