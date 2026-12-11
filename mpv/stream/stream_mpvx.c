/*
 * mpv/stream/stream_mpvx.c
 * C11 HTTP/2+3 & Disk-Spool Stream Bridge into mpvx-core (mpv-net + mpv-cache).
 */
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include "mpvx.h"

typedef struct mpvx_stream_priv {
    mpvx_net_stream_t *net;
    mpvx_disk_spool_t *spool;
    uint64_t pos;
    uint64_t size;
    bool seekable;
} mpvx_stream_priv_t;

mpvx_stream_priv_t *mpvx_stream_bridge_open(const char *url, const char *spool_path, uint64_t spool_max_bytes);
int64_t mpvx_stream_bridge_read(mpvx_stream_priv_t *priv, uint8_t *buf, size_t len);
mpvx_status_t mpvx_stream_bridge_seek(mpvx_stream_priv_t *priv, uint64_t offset);
void mpvx_stream_bridge_close(mpvx_stream_priv_t *priv);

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
    cfg.enable_http3 = true;
    cfg.enable_http2 = true;
    cfg.user_agent = "mpvx/0.1 (mpv Rust HTTP/2+3)";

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

    mpvx_net_stats_t st;
    if (mpvx_net_stats(net, &st) == MPVX_OK) {
        priv->size = st.content_length;
        priv->seekable = st.seekable;
    } else {
        priv->size = UINT64_MAX;
    }

    if (spool_path && spool_max_bytes > 0) {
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

    int64_t n = mpvx_net_read(priv->net, buf, len);
    if (n > 0) {
        if (priv->spool) {
            (void)mpvx_spool_write(priv->spool, priv->pos, buf, (size_t)n);
        }
        priv->pos += (uint64_t)n;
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
