/*
 * This file is part of mpv.
 *
 * mpv is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 */

#include <limits.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>

#include <libavformat/avformat.h>
#include <libavformat/avio.h>
#include <libavutil/avutil.h>
#include <libavutil/dict.h>

#include "config.h"
#include "common/common.h"
#include "common/global.h"
#include "common/msg.h"
#include "demux/avio_crypto.h"
#include "demux/demux.h"
#include "misc/bstr.h"
#include "misc/thread_tools.h"
#include "options/m_config.h"
#include "options/m_option.h"
#include "options/options.h"
#include "options/path.h"
#include "mpv_net.h"
#include "stream/cookies.h"
#include "stream/network.h"
#include "stream/stream.h"
#include "stream/stream_fasthttp.h"

struct fast_http_opts {
    bool enabled;
    int connections;
    int chunk_size;
    int cache_mb;
    int disk_cache;
    int disk_cache_mb;
    double stall_timeout;
    bool prefetch_tail;
    bool http3;
    int abr;
    int abr_mode;
    int64_t abr_cap;
};

#define OPT_BASE_STRUCT struct fast_http_opts
const struct m_sub_options fast_http_conf = {
    .opts = (const struct m_option[]){
        {"http-native", OPT_BOOL(enabled)},
        {"fast-http", OPT_ALIAS("http-native")},
        {"http-connections", OPT_INT(connections), M_RANGE(1, 16)},
        {"fast-http-connections", OPT_ALIAS("http-connections")},
        {"http-chunk-size", OPT_INT(chunk_size), M_RANGE(16384, 8 * 1024 * 1024)},
        {"fast-http-chunk-size", OPT_ALIAS("http-chunk-size")},
        {"http-cache-mb", OPT_INT(cache_mb), M_RANGE(4, 512)},
        {"fast-http-cache-mb", OPT_ALIAS("http-cache-mb")},
        {"http-disk-cache", OPT_CHOICE(disk_cache,
            {"auto", 0}, {"no", 1}, {"yes", 2})},
        {"fast-http-disk-cache", OPT_ALIAS("http-disk-cache")},
        {"http-disk-cache-mb", OPT_INT(disk_cache_mb), M_RANGE(16, 4096)},
        {"fast-http-disk-cache-mb", OPT_ALIAS("http-disk-cache-mb")},
        {"http-stall-timeout", OPT_DOUBLE(stall_timeout), M_RANGE(0.5, 120.0)},
        {"fast-http-stall-timeout", OPT_ALIAS("http-stall-timeout")},
        {"http-prefetch-tail", OPT_BOOL(prefetch_tail)},
        {"fast-http-prefetch-tail", OPT_ALIAS("http-prefetch-tail")},
        {"http-http3", OPT_BOOL(http3)},
        {"fast-http-http3", OPT_ALIAS("http-http3")},
        {"abr", OPT_CHOICE(abr, {"auto", 0}, {"no", 1}, {"yes", 2})},
        {"fast-http-abr", OPT_ALIAS("abr")},
        {"abr-mode", OPT_CHOICE(abr_mode,
            {"auto", 0}, {"max-height", 1}, {"max-bitrate", 2}, {"manual", 3})},
        {"fast-http-abr-mode", OPT_ALIAS("abr-mode")},
        {"abr-cap", OPT_INT64(abr_cap), M_RANGE(0, INT64_MAX)},
        {"fast-http-abr-cap", OPT_ALIAS("abr-cap")},
        {0}
    },
    .size = sizeof(struct fast_http_opts),
    .defaults = &(const struct fast_http_opts){
        .enabled = true,
        .connections = 4,
        .chunk_size = 1024 * 1024,
        .cache_mb = 16,
        .disk_cache = 0,
        .disk_cache_mb = 256,
        .stall_timeout = 8.0,
        .prefetch_tail = true,
        .http3 = false,
        .abr = 0,
        .abr_mode = 0,
        .abr_cap = 0,
    },
};

struct fasthttp_priv {
    struct stream *s;
    MpvNetStream *net;
    MpvNetAbrStream *abr;
    atomic_bool cancelled;
};

static bool is_socks_proxy_url(const char *p)
{
    if (!p)
        return false;
    bstr s = bstr_strip(bstr0(p));
    return bstr_case_startswith(s, bstr0("socks5h://")) ||
           bstr_case_startswith(s, bstr0("socks5://")) ||
           bstr_case_startswith(s, bstr0("socks4a://")) ||
           bstr_case_startswith(s, bstr0("socks4://"));
}

static bool is_manifest_url(const char *url)
{
    if (!url)
        return false;
    bstr u = bstr0(url);
    bstr path = u;
    bstr_split_tok(u, "?", &path, &(bstr){0});
    bstr_split_tok(path, "#", &path, &(bstr){0});
    return bstr_case_endswith(path, bstr0(".m3u8")) ||
           bstr_case_endswith(path, bstr0(".mpd"));
}

static void parse_http_url_parts(const char *url, bool *out_https,
                                 bstr *out_host, bstr *out_path)
{
    *out_https = false;
    *out_host = (bstr){0};
    *out_path = bstr0("/");
    if (!url || !url[0])
        return;

    bstr u = bstr0(url);
    bstr scheme = {0}, rest = u;
    if (bstr_split_tok(u, "://", &scheme, &rest)) {
        *out_https = bstrcasecmp(scheme, bstr0("https")) == 0;
    }
    bstr authority = rest;
    bstr path = bstr0("/");
    int slash = bstrchr(rest, '/');
    if (slash >= 0) {
        authority = bstr_splice(rest, 0, slash);
        path = bstr_cut(rest, slash);
    }
    int at = bstrrchr(authority, '@');
    if (at >= 0)
        authority = bstr_cut(authority, at + 1);
    if (authority.len > 0 && authority.start[0] == '[') {
        int close = bstrchr(authority, ']');
        if (close > 0)
            authority = bstr_splice(authority, 1, close);
    } else {
        int colon = bstrchr(authority, ':');
        if (colon >= 0)
            authority = bstr_splice(authority, 0, colon);
    }
    bstr clean_path = path;
    bstr_split_tok(clean_path, "?", &clean_path, &(bstr){0});
    bstr_split_tok(clean_path, "#", &clean_path, &(bstr){0});
    if (clean_path.len > 0)
        *out_path = clean_path;
    *out_host = authority;
}

static bool cookie_domain_matches(bstr host, bstr domain)
{
    if (domain.len == 0)
        return true;
    if (domain.start[0] == '.')
        domain = bstr_cut(domain, 1);
    if (domain.len == 0 || host.len < domain.len)
        return false;
    if (bstrcasecmp(host, domain) == 0)
        return true;
    size_t off = host.len - domain.len;
    if (host.start[off - 1] != '.')
        return false;
    return bstrcasecmp(bstr_cut(host, (int)off), domain) == 0;
}

static bool cookie_path_matches(bstr req_path, bstr cpath)
{
    if (cpath.len == 0)
        return true;
    if (!bstr_startswith(req_path, cpath))
        return false;
    if (req_path.len == cpath.len)
        return true;
    if (cpath.start[cpath.len - 1] == '/')
        return true;
    return req_path.start[cpath.len] == '/';
}

// Convert cookies_lavf() / AVIO cookie lines ("name=val; path=/; domain=...; secure")
// into a valid RFC 6265 Cookie request header containing only matching "name=val" pairs.
static char *format_cookie_header_for_url(void *ta_parent, const char *raw,
                                          const char *url)
{
    if (!raw || !raw[0])
        return NULL;

    bool is_https = false;
    bstr host = {0}, req_path = {0};
    parse_http_url_parts(url, &is_https, &host, &req_path);

    char *joined = talloc_strdup(ta_parent, "");
    bstr rest = bstr0(raw);
    while (rest.len > 0) {
        bstr line = bstr_getline(rest, &rest);
        line = bstr_strip(line);
        if (bstr_case_startswith(line, bstr0("Cookie:")))
            line = bstr_strip(bstr_cut(line, 7));
        if (line.len == 0)
            continue;

        bstr pair = {0}, attrs = {0};
        if (!bstr_split_tok(line, ";", &pair, &attrs)) {
            pair = line;
            attrs = (bstr){0};
        }
        pair = bstr_strip(pair);
        if (pair.len == 0 || bstrchr(pair, '=') < 0)
            continue;

        bstr domain = {0}, cpath = {0};
        bool secure = false;
        while (attrs.len > 0) {
            bstr tok = {0};
            if (!bstr_split_tok(attrs, ";", &tok, &attrs)) {
                tok = attrs;
                attrs = (bstr){0};
            }
            tok = bstr_strip(tok);
            if (bstrcasecmp(tok, bstr0("secure")) == 0) {
                secure = true;
            } else {
                bstr k = {0}, v = {0};
                if (bstr_split_tok(tok, "=", &k, &v)) {
                    k = bstr_strip(k);
                    v = bstr_strip(v);
                    if (bstrcasecmp(k, bstr0("domain")) == 0) {
                        domain = v;
                    } else if (bstrcasecmp(k, bstr0("path")) == 0) {
                        cpath = v;
                    }
                }
            }
        }

        if (secure && !is_https)
            continue;
        if (host.len > 0 && domain.len > 0 && !cookie_domain_matches(host, domain))
            continue;
        if (cpath.len > 0 && !cookie_path_matches(req_path, cpath))
            continue;

        joined = talloc_asprintf_append(joined, "%s%.*s",
                                        joined[0] ? "; " : "", BSTR_P(pair));
    }
    return joined[0] ? joined : NULL;
}

char *mp_fasthttp_extract_cookie_header(void *ta_parent, struct mpv_global *global,
                                        struct mp_log *log,
                                        struct mp_network_opts *net_opts,
                                        const char *url)
{
    if (!net_opts || !net_opts->cookies_enabled)
        return NULL;
    char *file = net_opts->cookies_file;
    if (file && file[0])
        file = mp_get_user_path(ta_parent, global, file);
    char *raw = cookies_lavf(ta_parent, global, log, file);
    return format_cookie_header_for_url(ta_parent, raw, url);
}

static void on_cancel(void *ctx)
{
    struct fasthttp_priv *p = ctx;
    atomic_store_explicit(&p->cancelled, true, memory_order_release);
    if (p->net)
        mpv_net_stream_cancel(p->net);
    if (p->abr)
        mpv_net_abr_cancel(p->abr);
}

static int fill_buffer(struct stream *s, void *buffer, int max_len)
{
    struct fasthttp_priv *p = s->priv;
    if (atomic_load_explicit(&p->cancelled, memory_order_acquire))
        return -1;
    int64_t r = -1;
    if (p->net) {
        r = mpv_net_stream_read_interruptible(p->net, buffer, max_len,
            s->read_interrupt.check, s->read_interrupt.context);
    } else if (p->abr) {
        r = mpv_net_abr_read_interruptible(p->abr, buffer, max_len,
            s->read_interrupt.check, s->read_interrupt.context);
    }
    if (r > 0)
        return (int)r;
    if (r == 0)
        return 0; // clean verified EOF (stream.c sets s->eof = true)
    return -1;    // error (distinct from clean EOF)
}

static int seek_f(struct stream *s, int64_t newpos)
{
    struct fasthttp_priv *p = s->priv;
    if (!p->net || newpos < 0)
        return 0;
    return mpv_net_stream_seek(p->net, (uint64_t)newpos) >= 0 ? 1 : 0;
}

static int64_t get_size(struct stream *s)
{
    struct fasthttp_priv *p = s->priv;
    return p->net ? mpv_net_stream_size(p->net) : -1;
}

static void copy_mpvnet_stats(const MpvNetStats *st, struct stream_fasthttp_stats *out)
{
    *out = (struct stream_fasthttp_stats){
        .bytes_downloaded = st->bytes_downloaded,
        .cache_hits = st->cache_hits,
        .bandwidth_bps = st->bandwidth_bps,
        .active_requests = st->active_requests,
        .retries = st->retries,
        .seeks = st->seeks,
        .current_variant = st->current_variant,
        .cached_ram_bytes = st->cached_ram_bytes,
        .cached_disk_bytes = st->cached_disk_bytes,
        .cached_range_start = st->cached_range_start,
        .cached_range_end = st->cached_range_end,
        .reconnects = st->reconnects,
        .stall_recoveries = st->stall_recoveries,
        .url_refreshes = st->url_refreshes,
        .is_sequential_seekable = st->is_sequential_seekable,
    };
}

static int control_f(struct stream *s, int cmd, void *arg)
{
    struct fasthttp_priv *p = s->priv;
    switch (cmd) {
    case STREAM_CTRL_GET_FASTHTTP_STATS: {
        struct stream_fasthttp_stats *out = arg;
        if (!out)
            return STREAM_ERROR;
        MpvNetStats st = {0};
        if (p->net) {
            mpv_net_stream_stats(p->net, &st);
        } else if (p->abr) {
            mpv_net_abr_stats(p->abr, &st);
        } else {
            return STREAM_UNSUPPORTED;
        }
        copy_mpvnet_stats(&st, out);
        return STREAM_OK;
    }
    case STREAM_CTRL_GET_ABR_VARIANTS: {
        if (!p->abr || !arg)
            return STREAM_UNSUPPORTED;
        struct stream_abr_variants *out = arg;
        memset(out, 0, sizeof(*out));
        uint32_t cnt = mpv_net_abr_variant_count(p->abr);
        if (cnt > STREAM_MAX_ABR_VARIANTS)
            cnt = STREAM_MAX_ABR_VARIANTS;
        out->num_variants = (int)cnt;
        MpvNetStats st = {0};
        mpv_net_abr_stats(p->abr, &st);
        out->current_variant = st.current_variant;
        for (uint32_t i = 0; i < cnt; i++) {
            MpvNetVariantInfo vi = {0};
            if (mpv_net_abr_variant_info(p->abr, i, &vi)) {
                out->variants[i] = (struct stream_abr_variant_info){
                    .bandwidth_bps = vi.bandwidth_bps,
                    .width = vi.width,
                    .height = vi.height,
                    .frame_rate = vi.frame_rate,
                };
            }
        }
        return STREAM_OK;
    }
    case STREAM_CTRL_SET_ABR_VARIANT: {
        if (!p->abr || !arg)
            return STREAM_UNSUPPORTED;
        int idx = *(int *)arg;
        return mpv_net_abr_set_variant(p->abr, idx) ? STREAM_OK : STREAM_ERROR;
    }
    case STREAM_CTRL_UPDATE_URL: {
        if (!p->net || !arg)
            return STREAM_UNSUPPORTED;
        return mpv_net_stream_update_url(p->net, (const char *)arg)
                   ? STREAM_OK : STREAM_ERROR;
    }
    case STREAM_CTRL_GET_TIME_LENGTH: {
        if (p->abr) {
            double dur = mpv_net_abr_duration(p->abr);
            if (dur > 0) {
                *(double *)arg = dur;
                return STREAM_OK;
            }
        }
        break;
    }
    case STREAM_CTRL_SEEK_TO_TIME: {
        if (p->abr && arg) {
            double req = *(double *)arg;
            double actual = mpv_net_abr_seek_time(p->abr, req);
            if (actual >= 0) {
                stream_drop_buffers(s);
                *(double *)arg = actual;
                return STREAM_OK;
            }
            return STREAM_ERROR;
        }
        break;
    }
    }
    return STREAM_UNSUPPORTED;
}

static void close_f(struct stream *s)
{
    struct fasthttp_priv *p = s->priv;
    if (!p)
        return;
    if (s->cancel)
        mp_cancel_set_cb(s->cancel, NULL, NULL);
    if (p->net) {
        MpvNetStats st = {0};
        mpv_net_stream_stats(p->net, &st);
        MP_VERBOSE(s, "[fasthttp] closed: downloaded=%" PRIu64 " B, cache_hits=%" PRIu64
                      ", ram=%" PRIu64 " B, disk=%" PRIu64 " B, seeks=%u, retries=%u, "
                      "reconnects=%u, stalls=%u, url_refreshes=%u\n",
                   st.bytes_downloaded, st.cache_hits, st.cached_ram_bytes,
                   st.cached_disk_bytes, st.seeks, st.retries,
                   st.reconnects, st.stall_recoveries, st.url_refreshes);
        mpv_net_stream_close(p->net);
        p->net = NULL;
    }
    if (p->abr) {
        MpvNetStats st = {0};
        mpv_net_abr_stats(p->abr, &st);
        MP_VERBOSE(s, "[fasthttp-abr] closed: downloaded=%" PRIu64 " B, variant=%d, "
                      "seeks=%u, retries=%u, stalls=%u\n",
                   st.bytes_downloaded, st.current_variant,
                   st.seeks, st.retries, st.stall_recoveries);
        mpv_net_abr_close(p->abr);
        p->abr = NULL;
    }
}

static int open_f(struct stream *s)
{
    if (s->mode != STREAM_READ || !s->url)
        return STREAM_UNSUPPORTED;

    struct fast_http_opts *opts = mp_get_config_group(s, s->global, &fast_http_conf);
    if (!opts || !opts->enabled)
        return STREAM_NO_MATCH;

    if (opts->http3 && !HAVE_RUST_HTTP3)
        MP_WARN(s, "HTTP/3 is unavailable in this build, using HTTP/1.1 or HTTP/2.\n");

    struct mp_network_opts *net_opts = mp_get_config_group(s, s->global, &mp_network_conf);
    if (net_opts && (net_opts->tls_ca_file ||
                     net_opts->tls_cert_file || net_opts->tls_key_file))
        return STREAM_NO_MATCH;

    void *tmp = talloc_new(NULL);
    struct demux_opts *demux_opts = mp_get_config_group(tmp, s->global, &demux_conf);
    struct MPOpts *mp_opts = mp_get_config_group(tmp, s->global, &mp_opt_root);

    int cache_mb = opts->cache_mb;
    int disk_mode = opts->disk_cache;
    if (demux_opts && demux_opts->low_memory) {
        cache_mb = MPMIN(cache_mb, 8);
        if (disk_mode == 0)
            disk_mode = 2; // spill aggressively when saving RAM
    }

    char *cust_headers = talloc_strdup(tmp, "");
    if (net_opts && net_opts->http_header_fields) {
        for (int n = 0; net_opts->http_header_fields[n]; n++) {
            cust_headers = talloc_asprintf_append(cust_headers, "%s\r\n",
                                                  net_opts->http_header_fields[n]);
        }
    }
    char *cookie_hdr = mp_fasthttp_extract_cookie_header(tmp, s->global, s->log, net_opts, s->url);

    MpvNetOpenOpts open_opts = {
        .url = s->url,
        .user_agent = net_opts ? net_opts->useragent : NULL,
        .referer = net_opts ? net_opts->referrer : NULL,
        .custom_headers = cust_headers[0] ? cust_headers : NULL,
        .http_proxy = net_opts ? net_opts->http_proxy : NULL,
        .timeout_secs = (net_opts && net_opts->timeout > 0) ? net_opts->timeout : 15.0,
        .tls_verify = net_opts ? net_opts->tls_verify : true,
        .concurrency = (uint32_t)opts->connections,
        .chunk_size = (uint32_t)opts->chunk_size,
        .max_cache_bytes = (uint32_t)((uint64_t)cache_mb * 1024u * 1024u),
        .prefetch_tail = opts->prefetch_tail,
        .stall_timeout_secs = opts->stall_timeout > 0.1 ? opts->stall_timeout : 8.0,
        .disk_cache_mode = (int32_t)disk_mode,
        .disk_cache_dir = NULL,
        .max_disk_cache_bytes = (uint64_t)opts->disk_cache_mb * 1024ULL * 1024ULL,
        .cookie_header = cookie_hdr,
        .enable_http3 = opts->http3,
        .url_refresh_cb = NULL,
        .url_refresh_ctx = NULL,
        .no_proxy = net_opts ? net_opts->no_proxy : NULL,
        .proxy_http1_only = net_opts ? net_opts->http_proxy_http1 : false,
    };

    MpvNetStream *ns = NULL;
    MpvNetAbrStream *abr = NULL;

    bool wants_abr = false;
    if (is_manifest_url(s->url)) {
        if (opts->abr == 2) {
            wants_abr = true;
        } else if (opts->abr == 0 &&
                   bstr_case_startswith(bstr0(s->url), bstr0("https://")) &&
                   !avio_find_protocol_name("https://example.com"))
        {
            wants_abr = true;
            MP_VERBOSE(s, "[fasthttp-abr] FFmpeg lacks HTTPS protocol support; using rustls ABR\n");
        }
    }

    if (wants_abr) {
        MpvNetAbrMode amode = (MpvNetAbrMode)opts->abr_mode;
        uint64_t acap = opts->abr_cap > 0 ? (uint64_t)opts->abr_cap : 0;
        // Integrate standard --hls-bitrate option when --abr-mode=auto
        if (opts->abr_mode == 0 && mp_opts) {
            if (mp_opts->hls_bitrate == 0) {
                amode = MPV_NET_ABR_MANUAL;
                acap = 0;
            } else if (mp_opts->hls_bitrate > 0 && mp_opts->hls_bitrate < INT_MAX) {
                amode = MPV_NET_ABR_MAX_BITRATE;
                acap = (uint64_t)mp_opts->hls_bitrate;
            }
        }
        abr = mpv_net_abr_open(&open_opts, amode, acap);
        if (!abr) {
            MP_VERBOSE(s, "[fasthttp-abr] open failed (%s), falling back to standard path\n",
                       mpv_net_last_error());
        }
    }

    if (!abr)
        ns = mpv_net_stream_open(&open_opts);
    talloc_free(tmp);

    bool is_socks = net_opts && is_socks_proxy_url(net_opts->http_proxy);

    if (!ns && !abr) {
        if (is_socks) {
            MP_ERR(s, "[fasthttp] SOCKS proxy open failed (%s); refusing direct lavf fallback to prevent IP/DNS leak\n",
                   mpv_net_last_error());
            return STREAM_ERROR;
        }
        MP_VERBOSE(s, "[fasthttp] open failed (%s), falling back to lavf\n",
                   mpv_net_last_error());
        return STREAM_NO_MATCH;
    }

    struct fasthttp_priv *p = talloc_zero(s, struct fasthttp_priv);
    p->s = s;
    p->net = ns;
    p->abr = abr;
    atomic_init(&p->cancelled, false);
    s->priv = p;

    if (s->cancel)
        mp_cancel_set_cb(s->cancel, on_cancel, p);

    if (ns) {
        const char *mime = mpv_net_stream_mime_type(ns);
        if (mime && mime[0])
            s->mime_type = talloc_strdup(s, mime);
        s->seekable = mpv_net_stream_is_seekable(ns);
        s->seek = s->seekable ? seek_f : NULL;
        s->get_size = get_size;
    } else {
        s->seekable = false;
        s->seek = NULL;
        s->get_size = NULL;
    }

    s->streaming = true;
    s->is_network = true;
    s->fill_buffer = fill_buffer;
    s->control = control_f;
    s->close = close_f;

    MP_VERBOSE(s, "[fasthttp%s] opened %s (seekable=%s, connections=%d, chunk=%d, cache=%dMiB, disk=%s)\n",
               abr ? "-abr" : "", s->url, s->seekable ? "yes" : "no",
               opts->connections, opts->chunk_size, cache_mb,
               disk_mode == 1 ? "no" : (disk_mode == 2 ? "yes" : "auto"));
    return STREAM_OK;
}

const stream_info_t stream_info_fasthttp = {
    .name = "fasthttp",
    .open = open_f,
    .protocols = (const char *const[]){"http", "https", NULL},
    .stream_origin = STREAM_ORIGIN_NET,
};

// Nested AVIOContext bridge for demux_lavf (HLS/DASH segments, sub-playlists, crypto+http)
struct fasthttp_avio_cookie {
    MpvNetStream *net;
    AVIOContext *transport;
    struct demuxer *demuxer;
    struct mp_cancel *cancel;
    struct mp_cancel *slave_cancel;
    int64_t pos;
    int64_t size;
};

static bool proto_in_csv(const char *csv, bstr proto)
{
    if (!csv || !csv[0])
        return false;
    bstr rest = bstr0(csv);
    while (rest.len > 0) {
        bstr tok;
        bstr_split_tok(rest, ",", &tok, &rest);
        if (bstr_equals(tok, proto))
            return true;
    }
    return false;
}

static bool is_proto_allowed(struct mp_log *log, bstr proto,
                             const char *whitelist, const char *blacklist)
{
    if (whitelist && !proto_in_csv(whitelist, proto)) {
        mp_err(log, "Protocol '%.*s' not on whitelist '%s'\n", BSTR_P(proto), whitelist);
        return false;
    }
    if (blacklist && proto_in_csv(blacklist, proto)) {
        mp_err(log, "Protocol '%.*s' on blacklist '%s'\n", BSTR_P(proto), blacklist);
        return false;
    }
    return true;
}

static void on_avio_cancel(void *ctx)
{
    struct fasthttp_avio_cookie *c = ctx;
    if (c->net)
        mpv_net_stream_cancel(c->net);
}

static bool interrupt_avio_read(void *ctx)
{
    return demux_read_interrupted(ctx);
}

static int avio_read_cb(void *opaque, uint8_t *buf, int buf_size)
{
    struct fasthttp_avio_cookie *c = opaque;
    if (!c || !c->net || demux_read_interrupted(c->demuxer))
        return AVERROR_EXIT;
    int64_t r = mpv_net_stream_read_interruptible(c->net, buf, buf_size,
                                                interrupt_avio_read, c->demuxer);
    if (r > 0) {
        c->pos += r;
        return (int)r;
    }
    if (demux_read_interrupted(c->demuxer))
        return AVERROR_EXIT;
    if (r == 0)
        return AVERROR_EOF;
    return AVERROR(EIO);
}

static int64_t avio_seek_cb(void *opaque, int64_t offset, int whence)
{
    struct fasthttp_avio_cookie *c = opaque;
    if (!c || !c->net)
        return AVERROR(EINVAL);
    if (whence == AVSEEK_SIZE)
        return c->size >= 0 ? c->size : AVERROR(ENOSYS);
    if (!mpv_net_stream_is_seekable(c->net))
        return AVERROR(ENOSYS);

    int64_t target = offset;
    if (whence == SEEK_CUR) {
        target = c->pos + offset;
    } else if (whence == SEEK_END) {
        if (c->size < 0)
            return AVERROR(ENOSYS);
        target = c->size + offset;
    } else if (whence != SEEK_SET) {
        return AVERROR(EINVAL);
    }
    if (target < 0)
        return AVERROR(EINVAL);

    int64_t r = mpv_net_stream_seek(c->net, (uint64_t)target);
    if (r < 0)
        return AVERROR(EIO);
    c->pos = r;
    return r;
}

static int open_nested_transport(struct demuxer *demuxer, AVIOContext **pb_out,
                                 void **cookie_out, const char *url, int flags,
                                 AVDictionary **options,
                                 const char *whitelist, const char *blacklist)
{
    if (flags & AVIO_FLAG_WRITE)
        return AVERROR(ENOSYS);
    if (demuxer->cancel && mp_cancel_test(demuxer->cancel))
        return AVERROR_EXIT;

    bstr proto = mp_split_proto(bstr0(url), NULL);
    if (!bstr_equals0(proto, "http") && !bstr_equals0(proto, "https"))
        return AVERROR(ENOSYS);

    if (!is_proto_allowed(demuxer->log, proto, whitelist, blacklist))
        return AVERROR(EACCES);

    struct fast_http_opts *opts = mp_get_config_group(NULL, demuxer->global, &fast_http_conf);
    bool enabled = opts && opts->enabled;
    int connections = opts ? MPMIN(opts->connections, 2) : 2;
    int chunk_sz = opts ? MPMIN(opts->chunk_size, 512 * 1024) : 512 * 1024;
    double stall_secs = (opts && opts->stall_timeout > 0.1) ? opts->stall_timeout : 8.0;
    bool http3 = opts && opts->http3;
    talloc_free(opts);
    if (!enabled)
        return AVERROR(ENOSYS);

    struct mp_network_opts *net_opts = mp_get_config_group(NULL, demuxer->global, &mp_network_conf);
    if (net_opts && (net_opts->tls_ca_file ||
                     net_opts->tls_cert_file || net_opts->tls_key_file))
    {
        talloc_free(net_opts);
        return AVERROR(ENOSYS);
    }

    // Sub-ranges bounded by end_offset (#EXT-X-BYTERANGE) defer safely to lavf
    int64_t start_offset = 0;
    if (options && *options) {
        AVDictionaryEntry *end_e = av_dict_get(*options, "end_offset", NULL, 0);
        if (end_e && end_e->value && strtoll(end_e->value, NULL, 10) > 0) {
            talloc_free(net_opts);
            return AVERROR(ENOSYS);
        }
        AVDictionaryEntry *off_e = av_dict_get(*options, "offset", NULL, 0);
        if (off_e && off_e->value)
            start_offset = strtoll(off_e->value, NULL, 10);
    }

    void *tmp = talloc_new(NULL);
    const char *ua = net_opts ? net_opts->useragent : NULL;
    const char *proxy = net_opts ? net_opts->http_proxy : NULL;
    char *cust_headers = talloc_strdup(tmp, "");
    if (net_opts && net_opts->http_header_fields) {
        for (int n = 0; net_opts->http_header_fields[n]; n++) {
            cust_headers = talloc_asprintf_append(cust_headers, "%s\r\n",
                                                  net_opts->http_header_fields[n]);
        }
    }
    char *cookie_hdr = mp_fasthttp_extract_cookie_header(tmp, demuxer->global, demuxer->log, net_opts, url);

    if (options && *options) {
        AVDictionaryEntry *e;
        if ((e = av_dict_get(*options, "user_agent", NULL, 0)) && e->value && e->value[0])
            ua = e->value;
        if ((e = av_dict_get(*options, "http_proxy", NULL, 0)) && e->value && e->value[0])
            proxy = e->value;
        if ((e = av_dict_get(*options, "headers", NULL, 0)) && e->value && e->value[0])
            cust_headers = talloc_asprintf_append(cust_headers, "%s", e->value);
        if ((e = av_dict_get(*options, "cookies", NULL, 0)) && e->value && e->value[0])
            cookie_hdr = format_cookie_header_for_url(tmp, e->value, url);
    }

    MpvNetOpenOpts open_opts = {
        .url = url,
        .user_agent = ua,
        .referer = net_opts ? net_opts->referrer : NULL,
        .custom_headers = cust_headers[0] ? cust_headers : NULL,
        .http_proxy = proxy,
        .timeout_secs = (net_opts && net_opts->timeout > 0) ? net_opts->timeout : 15.0,
        .tls_verify = net_opts ? net_opts->tls_verify : true,
        .concurrency = (uint32_t)connections,
        .chunk_size = (uint32_t)chunk_sz,
        .max_cache_bytes = 4 * 1024 * 1024, // lightweight segment cache
        .prefetch_tail = false,
        .stall_timeout_secs = stall_secs,
        .disk_cache_mode = 1, // Off: short-lived nested segments stay off disk
        .disk_cache_dir = NULL,
        .max_disk_cache_bytes = 0,
        .cookie_header = cookie_hdr,
        .enable_http3 = http3,
        .url_refresh_cb = NULL,
        .url_refresh_ctx = NULL,
        .no_proxy = net_opts ? net_opts->no_proxy : NULL,
        .proxy_http1_only = net_opts ? net_opts->http_proxy_http1 : false,
    };

    MpvNetStream *ns = mpv_net_stream_open(&open_opts);
    talloc_free(tmp);
    talloc_free(net_opts);
    if (!ns)
        return AVERROR(EIO);
    if (demuxer->cancel && mp_cancel_test(demuxer->cancel)) {
        mpv_net_stream_close(ns);
        return AVERROR_EXIT;
    }

    if (start_offset > 0 && mpv_net_stream_seek(ns, (uint64_t)start_offset) < 0) {
        mpv_net_stream_close(ns);
        return AVERROR(ENOSYS);
    }

    struct fasthttp_avio_cookie *c = talloc_zero(NULL, struct fasthttp_avio_cookie);
    c->net = ns;
    c->demuxer = demuxer;
    c->cancel = demuxer->cancel;
    c->pos = start_offset;
    c->size = mpv_net_stream_size(ns);

    const int buf_sz = 32 * 1024;
    void *buf = av_malloc(buf_sz);
    if (!buf) {
        mpv_net_stream_close(ns);
        talloc_free(c);
        return AVERROR(ENOMEM);
    }
    AVIOContext *pb = avio_alloc_context(buf, buf_sz, 0, c, avio_read_cb, NULL, avio_seek_cb);
    if (!pb) {
        av_free(buf);
        mpv_net_stream_close(ns);
        talloc_free(c);
        return AVERROR(ENOMEM);
    }
    pb->seekable = mpv_net_stream_is_seekable(ns) ? AVIO_SEEKABLE_NORMAL : 0;
    if (demuxer->cancel) {
        c->slave_cancel = mp_cancel_new(c);
        mp_cancel_set_cb(c->slave_cancel, on_avio_cancel, c);
        mp_cancel_set_parent(c->slave_cancel, demuxer->cancel);
    }

    *pb_out = pb;
    *cookie_out = c;
    return 0;
}

static void close_nested_transport(AVIOContext *pb, struct fasthttp_avio_cookie *c)
{
    if (pb) {
        av_freep(&pb->buffer);
        avio_context_free(&pb);
    }
    if (c) {
        if (c->slave_cancel) {
            mp_cancel_set_parent(c->slave_cancel, NULL);
            TA_FREEP(&c->slave_cancel);
        }
        if (c->net) {
            mpv_net_stream_cancel(c->net);
            mpv_net_stream_close(c->net);
            c->net = NULL;
        }
        talloc_free(c);
    }
}

int mp_fasthttp_avio_open(struct demuxer *demuxer, AVIOContext **pb_out,
                          void **cookie_out, const char *url, int flags,
                          AVDictionary **options,
                          const char *whitelist, const char *blacklist)
{
    *pb_out = NULL;
    *cookie_out = NULL;

    if (!url || (flags & AVIO_FLAG_WRITE))
        return AVERROR(ENOSYS);
    if (demuxer->cancel && mp_cancel_test(demuxer->cancel))
        return AVERROR_EXIT;

    if (options && *options) {
        AVDictionaryEntry *e;
        if ((e = av_dict_get(*options, "protocol_whitelist", NULL, 0)))
            whitelist = e->value;
        if ((e = av_dict_get(*options, "protocol_blacklist", NULL, 0)))
            blacklist = e->value;
    }

    bstr rest = bstr0(url);
    if (bstr_eatstart0(&rest, "crypto+") || bstr_eatstart0(&rest, "crypto:")) {
        if (!is_proto_allowed(demuxer->log, bstr0("crypto"), whitelist, blacklist))
            return AVERROR(EACCES);
        if (!options || !*options)
            return AVERROR(ENOSYS);
        AVDictionaryEntry *key_e = av_dict_get(*options, "key", NULL, 0);
        AVDictionaryEntry *iv_e = av_dict_get(*options, "iv", NULL, 0);
        if (!key_e || !iv_e)
            return AVERROR(ENOSYS);

        void *tmp = talloc_new(NULL);
        bstr key = {0}, iv = {0};
        bstr_decode_hex(tmp, bstr0(key_e->value), &key);
        bstr_decode_hex(tmp, bstr0(iv_e->value), &iv);

        AVIOContext *transport = NULL;
        void *cookie = NULL;
        int r = open_nested_transport(demuxer, &transport, &cookie, rest.start,
                                      flags, options, whitelist, blacklist);
        if (r >= 0) {
            AVIOContext *wrapper = NULL;
            r = mp_avio_crypto_open(&wrapper, transport, key, iv);
            if (r < 0) {
                close_nested_transport(transport, cookie);
            } else {
                av_dict_set(options, "key", NULL, 0);
                av_dict_set(options, "iv", NULL, 0);
                ((struct fasthttp_avio_cookie *)cookie)->transport = transport;
                *pb_out = wrapper;
                *cookie_out = cookie;
            }
        }
        talloc_free(tmp);
        return r;
    }

    return open_nested_transport(demuxer, pb_out, cookie_out, url, flags,
                                 options, whitelist, blacklist);
}

void mp_fasthttp_avio_close(AVIOContext *pb, void *cookie)
{
    struct fasthttp_avio_cookie *c = cookie;
    if (!c)
        return;
    AVIOContext *transport = c->transport;
    if (transport) {
        mp_avio_crypto_close(&pb);
    } else {
        transport = pb;
    }
    close_nested_transport(transport, c);
}
