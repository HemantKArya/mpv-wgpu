/*
 * mpv/player/seek_preview_native.c
 * 100% Native C11 + Rust 4-Tier Hover Seek-Preview Controller (Zero Lua, Zero Double-Player).
 */
#include <math.h>
#include <stdlib.h>
#include <string.h>
#if !defined(MPVX_STANDALONE_PREVIEW_TEST) && defined(__has_include)
#if __has_include("config.h") && __has_include(<libavcodec/avcodec.h>)
#define MPVX_HAVE_FFMPEG_PREVIEW 1
#endif
#endif

#ifdef MPVX_HAVE_FFMPEG_PREVIEW
#include <libavcodec/avcodec.h>
#include <libavformat/avformat.h>
#include <libavutil/dict.h>
#include <libavutil/imgutils.h>
#include <libswscale/swscale.h>
#endif
#include "seek_preview_native.h"

struct mp_seek_preview_ctx {
    mpvx_preview_t *rust_engine;
    mp_seek_preview_opts_t opts;
};

mp_seek_preview_ctx_t *mp_seek_preview_init(const mp_seek_preview_opts_t *opts)
{
    mp_seek_preview_opts_t cfg = {
        .enabled = true,
        .max_dim = 280,
        .max_tiles = 160,
        .max_ram_bytes = 24u * 1024u * 1024u,
        .network_policy = 0,
    };
    if (opts)
        cfg = *opts;

    mp_seek_preview_ctx_t *ctx = calloc(1, sizeof(*ctx));
    if (!ctx)
        return NULL;
    ctx->opts = cfg;

    if (cfg.enabled) {
        ctx->rust_engine = mpvx_preview_create(
            cfg.max_dim,
            cfg.max_tiles,
            cfg.max_ram_bytes,
            cfg.network_policy
        );
        if (!ctx->rust_engine) {
            free(ctx);
            return NULL;
        }
    }
    return ctx;
}

size_t mp_seek_preview_attach_vtt(mp_seek_preview_ctx_t *ctx, const char *vtt, size_t len)
{
    if (!ctx || !ctx->rust_engine || !vtt || len == 0)
        return 0;
    return mpvx_preview_load_vtt(ctx->rust_engine, vtt, len);
}

mpvx_status_t mp_seek_preview_store_tile(
    mp_seek_preview_ctx_t *ctx,
    double ts_secs,
    uint32_t width,
    uint32_t height,
    const uint8_t *tile_bytes,
    size_t tile_len
)
{
    if (!ctx || !ctx->rust_engine)
        return MPVX_ERR_INVALID_ARG;
    return mpvx_preview_put_tile(ctx->rust_engine, ts_secs, width, height, tile_bytes, tile_len);
}

mpvx_status_t mp_seek_preview_on_hover(
    mp_seek_preview_ctx_t *ctx,
    double hover_ts_secs,
    bool is_network_stream,
    bool in_demux_or_spool_cache,
    mpvx_preview_result_t *out_res
)
{
    if (!ctx || !out_res)
        return MPVX_ERR_INVALID_ARG;
    if (!ctx->opts.enabled || !ctx->rust_engine) {
        *out_res = (mpvx_preview_result_t){.tier = MPVX_PREVIEW_SKIPPED};
        return MPVX_OK;
    }
    return mpvx_preview_query(
        ctx->rust_engine,
        hover_ts_secs,
        is_network_stream,
        in_demux_or_spool_cache,
        out_res
    );
}

int64_t mp_seek_preview_copy_tile(mp_seek_preview_ctx_t *ctx, double timestamp,
                                  uint8_t *out, size_t capacity)
{
    if (!ctx || !ctx->rust_engine)
        return MPVX_ERR_INVALID_ARG;
    return mpvx_preview_copy_tile(ctx->rust_engine, timestamp, out, capacity);
}

int64_t mp_seek_preview_copy_storyboard_uri(mp_seek_preview_ctx_t *ctx, double timestamp,
                                            char *out, size_t capacity)
{
    if (!ctx || !ctx->rust_engine)
        return MPVX_ERR_INVALID_ARG;
    return mpvx_preview_copy_storyboard_uri(ctx->rust_engine, timestamp, out, capacity);
}

bool mp_seek_preview_decode_frame(const char *path, double ts_secs, uint32_t max_dim,
                                  uint8_t **out_jpeg, size_t *out_len,
                                  uint32_t *out_w, uint32_t *out_h)
{
#ifndef MPVX_HAVE_FFMPEG_PREVIEW
    (void)path; (void)ts_secs; (void)max_dim;
    (void)out_jpeg; (void)out_len; (void)out_w; (void)out_h;
    return false;
#else
    if (!path || !path[0] || !isfinite(ts_secs) || ts_secs < 0.0 ||
        !out_jpeg || !out_len || !out_w || !out_h)
        return false;

    *out_jpeg = NULL;
    *out_len = 0;
    *out_w = 0;
    *out_h = 0;

    if (max_dim < 64)
        max_dim = 64;
    if (max_dim > 640)
        max_dim = 640;

    bool ok = false;
    AVFormatContext *fmt = NULL;
    AVDictionary *open_opts = NULL;
    AVCodecContext *dec_ctx = NULL;
    AVCodecContext *enc_ctx = NULL;
    struct SwsContext *sws = NULL;
    AVFrame *frame = NULL;
    AVFrame *scaled = NULL;
    AVPacket *pkt = NULL;
    AVPacket *jpg_pkt = NULL;

    av_dict_set(&open_opts, "rw_timeout", "5000000", 0);
    if (avformat_open_input(&fmt, path, NULL, &open_opts) < 0)
        goto cleanup;
    if (avformat_find_stream_info(fmt, NULL) < 0)
        goto cleanup;

    int vidx = av_find_best_stream(fmt, AVMEDIA_TYPE_VIDEO, -1, -1, NULL, 0);
    if (vidx < 0)
        goto cleanup;

    AVStream *vst = fmt->streams[vidx];
    const AVCodec *dec = avcodec_find_decoder(vst->codecpar->codec_id);
    if (!dec)
        goto cleanup;

    dec_ctx = avcodec_alloc_context3(dec);
    if (!dec_ctx || avcodec_parameters_to_context(dec_ctx, vst->codecpar) < 0)
        goto cleanup;
    dec_ctx->thread_count = 1;
    if (avcodec_open2(dec_ctx, dec, NULL) < 0)
        goto cleanup;

    if (ts_secs > 0.0) {
        int64_t seek_ts = (vst->time_base.num > 0 && vst->time_base.den > 0)
            ? (int64_t)(ts_secs / av_q2d(vst->time_base))
            : (int64_t)(ts_secs * AV_TIME_BASE);
        int seek_stream = (vst->time_base.num > 0 && vst->time_base.den > 0) ? vidx : -1;
        av_seek_frame(fmt, seek_stream, seek_ts, AVSEEK_FLAG_BACKWARD);
        avcodec_flush_buffers(dec_ctx);
    }

    frame = av_frame_alloc();
    pkt = av_packet_alloc();
    if (!frame || !pkt)
        goto cleanup;

    bool got_frame = false;
    for (int tries = 0; tries < 256 && av_read_frame(fmt, pkt) >= 0; tries++) {
        if (pkt->stream_index == vidx) {
            if (avcodec_send_packet(dec_ctx, pkt) >= 0) {
                if (avcodec_receive_frame(dec_ctx, frame) == 0) {
                    got_frame = true;
                    av_packet_unref(pkt);
                    break;
                }
            }
        }
        av_packet_unref(pkt);
    }
    if (!got_frame) {
        avcodec_send_packet(dec_ctx, NULL);
        if (avcodec_receive_frame(dec_ctx, frame) == 0)
            got_frame = true;
    }
    if (!got_frame || frame->width <= 0 || frame->height <= 0)
        goto cleanup;

    int dst_w = frame->width;
    int dst_h = frame->height;
    if (dst_w > (int)max_dim || dst_h > (int)max_dim) {
        if (dst_w >= dst_h) {
            dst_h = (int)((int64_t)dst_h * (int64_t)max_dim / dst_w);
            dst_w = (int)max_dim;
        } else {
            dst_w = (int)((int64_t)dst_w * (int64_t)max_dim / dst_h);
            dst_h = (int)max_dim;
        }
    }
    dst_w = (dst_w & ~1) > 0 ? (dst_w & ~1) : 2;
    dst_h = (dst_h & ~1) > 0 ? (dst_h & ~1) : 2;

    scaled = av_frame_alloc();
    if (!scaled)
        goto cleanup;
    scaled->format = AV_PIX_FMT_YUVJ420P;
    scaled->width = dst_w;
    scaled->height = dst_h;
    if (av_frame_get_buffer(scaled, 32) < 0)
        goto cleanup;

    sws = sws_getContext(frame->width, frame->height, (enum AVPixelFormat)frame->format,
                         dst_w, dst_h, AV_PIX_FMT_YUVJ420P,
                         SWS_BILINEAR, NULL, NULL, NULL);
    if (!sws)
        goto cleanup;
    sws_scale(sws, (const uint8_t *const *)frame->data, frame->linesize,
              0, frame->height, scaled->data, scaled->linesize);

    const AVCodec *enc = avcodec_find_encoder(AV_CODEC_ID_MJPEG);
    if (!enc)
        goto cleanup;
    enc_ctx = avcodec_alloc_context3(enc);
    if (!enc_ctx)
        goto cleanup;
    enc_ctx->pix_fmt = AV_PIX_FMT_YUVJ420P;
    enc_ctx->width = dst_w;
    enc_ctx->height = dst_h;
    enc_ctx->time_base = (AVRational){1, 25};
    enc_ctx->strict_std_compliance = FF_COMPLIANCE_UNOFFICIAL;
    if (avcodec_open2(enc_ctx, enc, NULL) < 0)
        goto cleanup;

    jpg_pkt = av_packet_alloc();
    if (!jpg_pkt)
        goto cleanup;
    if (avcodec_send_frame(enc_ctx, scaled) < 0)
        goto cleanup;
    if (avcodec_receive_packet(enc_ctx, jpg_pkt) < 0 || jpg_pkt->size <= 0)
        goto cleanup;

    uint8_t *buf = malloc((size_t)jpg_pkt->size);
    if (!buf)
        goto cleanup;
    memcpy(buf, jpg_pkt->data, (size_t)jpg_pkt->size);
    *out_jpeg = buf;
    *out_len = (size_t)jpg_pkt->size;
    *out_w = (uint32_t)dst_w;
    *out_h = (uint32_t)dst_h;
    ok = true;

cleanup:
    av_packet_free(&jpg_pkt);
    av_packet_free(&pkt);
    av_frame_free(&scaled);
    av_frame_free(&frame);
    sws_freeContext(sws);
    avcodec_free_context(&enc_ctx);
    avcodec_free_context(&dec_ctx);
    avformat_close_input(&fmt);
    av_dict_free(&open_opts);
    return ok;
#endif
}

void mp_seek_preview_uninit(mp_seek_preview_ctx_t *ctx)
{
    if (!ctx)
        return;
    if (ctx->rust_engine)
        mpvx_preview_destroy(ctx->rust_engine);
    free(ctx);
}
