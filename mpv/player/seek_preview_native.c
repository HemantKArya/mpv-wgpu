/*
 * mpv/player/seek_preview_native.c
 * 100% Native C11 + Rust 4-Tier Hover Seek-Preview Controller (Zero Lua, Zero Double-Player).
 */
#include <stdlib.h>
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

void mp_seek_preview_uninit(mp_seek_preview_ctx_t *ctx)
{
    if (!ctx)
        return;
    if (ctx->rust_engine)
        mpvx_preview_destroy(ctx->rust_engine);
    free(ctx);
}
