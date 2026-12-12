/*
 * mpv/stream/stream_mpvx.c
 * C11 HTTP/2+3 & Disk-Spool Stream Driver + Bridge into mpvx-core (mpv-net + mpv-cache).
 */
#include <limits.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "mpvx.h"
#include "common/common.h"
#include "common/global.h"
#include "common/msg.h"
#include "options/m_config.h"
#include "stream.h"
#include "network.h"

typedef struct mpvx_stream_priv {
    mpvx_net_stream_t *net;
    mpvx_disk_spool_t *spool;
    uint64_t pos;
    uint64_t net_pos;
    uint64_t size;
    bool seekable;
} mpvx_stream_priv_t;

mpvx_stream_priv_t *mpvx_stream_bridge_open(const char *url, const char *spool_path, uint64_t spool_max_bytes);
int64_t mpvx_stream_bridge_read(mpvx_stream_priv_t *priv, uint8_t *buf, size_t len);
mpvx_status_t mpvx_stream_bridge_seek(mpvx_stream_priv_t *priv, uint64_t offset);
void mpvx_stream_bridge_close(mpvx_stream_priv_t *priv);
bool mpvx_stream_get_live_stats(struct stream *s, mpvx_net_stats_t *out_stats, bool *out_spool_active);

mpvx_stream_priv_t *mpvx_stream_bridge_open(const char *url, const char *spool_path, uint64_t spool_max_bytes)
{
    if (!url) {
        return NULL;
    }
    if (mpvx_init(0) != MPVX_OK) {
        return NULL;
    }

    mpvx_net_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    cfg.connect_timeout_ms = 10000;
    cfg.read_timeout_ms = 15000;
    cfg.max_retries = 8;
    cfg.base_backoff_ms = 250;
    cfg.max_backoff_ms = 12000;
    cfg.enable_http2 = true;
    cfg.user_agent = "mpvx/0.2 (mpv Rust HTTP/2+3)";

    mpvx_net_stream_t *net = mpvx_net_open(url, &cfg);
    if (!net) {
        return NULL;
    }

    mpvx_stream_priv_t *priv = calloc(1, sizeof(*priv));
    if (!priv) {
        mpvx_net_close(net);
        return NULL;
    }
    priv->net = net;

    mpvx_net_stats_t st = {0};
    if (mpvx_net_stats(net, &st) == MPVX_OK) {
        priv->size = st.content_length;
        priv->seekable = st.seekable;
    } else {
        priv->size = UINT64_MAX;
    }

    if (priv->seekable && spool_path && spool_max_bytes > 0) {
        priv->spool = mpvx_spool_open(spool_path, spool_max_bytes);
    }
    return priv;
}

int64_t mpvx_stream_bridge_read(mpvx_stream_priv_t *priv, uint8_t *buf, size_t len)
{
    if (!priv || !buf || len == 0) {
        return MPVX_ERR_INVALID_ARG;
    }

    /* Fast path: serve previously spooled range from indexed disk cache. */
    if (priv->spool) {
        int64_t hit = mpvx_spool_read(priv->spool, priv->pos, buf, len);
        if (hit > 0) {
            priv->pos += (uint64_t)hit;
            return hit;
        }
    }

    if (priv->net_pos != priv->pos) {
        mpvx_status_t ret = mpvx_net_seek(priv->net, priv->pos);
        if (ret != MPVX_OK)
            return ret;
        priv->net_pos = priv->pos;
    }
    int64_t n = mpvx_net_read(priv->net, buf, len);
    if (n > 0) {
        if (priv->spool) {
            (void)mpvx_spool_write(priv->spool, priv->pos, buf, (size_t)n);
        }
        priv->pos += (uint64_t)n;
        priv->net_pos += (uint64_t)n;
    }
    return n;
}

mpvx_status_t mpvx_stream_bridge_seek(mpvx_stream_priv_t *priv, uint64_t offset)
{
    if (!priv) {
        return MPVX_ERR_INVALID_ARG;
    }
    mpvx_status_t st = mpvx_net_seek(priv->net, offset);
    if (st == MPVX_OK) {
        priv->pos = offset;
        priv->net_pos = offset;
    }
    return st;
}

void mpvx_stream_bridge_close(mpvx_stream_priv_t *priv)
{
    if (!priv) {
        return;
    }
    if (priv->spool) {
        mpvx_spool_close(priv->spool);
    }
    if (priv->net) {
        mpvx_net_close(priv->net);
    }
    free(priv);
}

/* ============================================================================
 * Native mpv stream_info_t integration (routes normal http:// & https:// URLs)
 * ========================================================================== */

static int mpvx_fill_buffer(struct stream *s, void *buffer, int max_len)
{
    mpvx_stream_priv_t *priv = s->priv;
    if (!priv || max_len <= 0)
        return 0;
    int64_t n = mpvx_stream_bridge_read(priv, (uint8_t *)buffer, (size_t)max_len);
    if (n < 0)
        MP_ERR(s, "mpvx HTTP read failed: %s\n", mpvx_last_error());
    if (n <= 0)
        return 0;
    return (int)n;
}

static int mpvx_seek(struct stream *s, int64_t newpos)
{
    mpvx_stream_priv_t *priv = s->priv;
    if (!priv || newpos < 0)
        return 0;
    return mpvx_stream_bridge_seek(priv, (uint64_t)newpos) == MPVX_OK ? 1 : 0;
}

static int64_t mpvx_get_size(struct stream *s)
{
    mpvx_stream_priv_t *priv = s->priv;
    if (!priv || priv->size == UINT64_MAX || priv->size > (uint64_t)INT64_MAX)
        return -1;
    return (int64_t)priv->size;
}

static void mpvx_close(struct stream *s)
{
    mpvx_stream_priv_t *priv = s->priv;
    s->priv = NULL;
    mpvx_stream_bridge_close(priv);
}

static int mpvx_open(struct stream *s)
{
    if (s->mode != STREAM_READ)
        return STREAM_UNSUPPORTED;

    struct mp_network_opts *opts = mp_get_config_group(s, s->global, &mp_network_conf);
    if (!opts || !opts->mpvx_net_enabled)
        return STREAM_UNSUPPORTED;

    /* Fall back cleanly to libcurl/FFmpeg when custom headers, cookies, or referrer are set. */
    if ((opts->http_header_fields && opts->http_header_fields[0]) ||
        opts->cookies_enabled ||
        (opts->referrer && opts->referrer[0]) ||
        opts->tls_ca_file || opts->tls_cert_file || opts->tls_key_file ||
        !opts->tls_verify) {
        return STREAM_UNSUPPORTED;
    }

    if (mpvx_init(0) != MPVX_OK)
        return STREAM_UNSUPPORTED;

    mpvx_net_config_t cfg;
    memset(&cfg, 0, sizeof(cfg));
    double requested_ms = opts->timeout > 0 ? opts->timeout * 1000.0 : 15000.0;
    uint32_t timeout_ms = (uint32_t)MPCLAMP(requested_ms, 1000.0, UINT32_MAX);
    cfg.connect_timeout_ms = timeout_ms;
    cfg.read_timeout_ms = timeout_ms;
    cfg.max_retries = (uint32_t)(opts->mpvx_net_max_retries >= 0 ? opts->mpvx_net_max_retries : 8);
    cfg.base_backoff_ms = 250;
    cfg.max_backoff_ms = 12000;
    cfg.enable_http3 = opts->mpvx_net_http3;
    cfg.enable_http2 = opts->mpvx_net_http2;
    cfg.user_agent = (opts->useragent && opts->useragent[0]) ? opts->useragent : "mpvx/0.2 (mpv Rust HTTP/2+3)";
    cfg.proxy_url = (opts->http_proxy && opts->http_proxy[0]) ? opts->http_proxy : NULL;

    mpvx_net_stream_t *net = mpvx_net_open(s->url, &cfg);
    if (!net) {
        MP_VERBOSE(s, "mpvx-net open failed (%s); falling back to next HTTP backend\n",
                   mpvx_last_error() ? mpvx_last_error() : "unknown");
        return STREAM_UNSUPPORTED;
    }

    mpvx_stream_priv_t *priv = calloc(1, sizeof(*priv));
    if (!priv) {
        mpvx_net_close(net);
        return STREAM_ERROR;
    }
    priv->net = net;

    mpvx_net_stats_t st = {0};
    if (mpvx_net_stats(net, &st) == MPVX_OK) {
        priv->size = st.content_length;
        priv->seekable = st.seekable;
    } else {
        priv->size = UINT64_MAX;
    }

    if (priv->seekable && opts->mpvx_spool_path && opts->mpvx_spool_path[0] &&
        opts->mpvx_spool_max_bytes > 0) {
        priv->spool = mpvx_spool_open(opts->mpvx_spool_path, (uint64_t)opts->mpvx_spool_max_bytes);
        if (priv->spool) {
            MP_VERBOSE(s, "mpvx disk spool active at %s (max %" PRId64 " bytes)\n",
                       opts->mpvx_spool_path, opts->mpvx_spool_max_bytes);
        }
    }

    s->priv = priv;
    s->fill_buffer = mpvx_fill_buffer;
    s->seek = priv->seekable ? mpvx_seek : NULL;
    s->get_size = mpvx_get_size;
    s->close = mpvx_close;
    s->seekable = priv->seekable;
    s->is_network = true;
    s->streaming = true;
    MP_VERBOSE(s, "Opened stream via mpvx Rust HTTP/%u.%u bridge (seekable=%d)\n",
               st.active_http_version / 10u, st.active_http_version % 10u, priv->seekable);
    return STREAM_OK;
}

static const char *const mpvx_protocols[] = {
    "http", "https", NULL
};

const stream_info_t stream_info_mpvx = {
    .name = "mpvx",
    .open = mpvx_open,
    .protocols = mpvx_protocols,
    .stream_origin = STREAM_ORIGIN_NET,
};

bool mpvx_stream_get_live_stats(struct stream *s, mpvx_net_stats_t *out_stats, bool *out_spool_active)
{
    if (!s || s->info != &stream_info_mpvx || !s->priv || !out_stats)
        return false;
    mpvx_stream_priv_t *priv = s->priv;
    if (out_spool_active)
        *out_spool_active = (priv->spool != NULL);
    return mpvx_net_stats(priv->net, out_stats) == MPVX_OK;
}
