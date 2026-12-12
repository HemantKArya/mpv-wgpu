#ifndef MPV_SEEK_PREVIEW_NATIVE_H
#define MPV_SEEK_PREVIEW_NATIVE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "mpvx.h"

typedef struct mp_seek_preview_ctx mp_seek_preview_ctx_t;

typedef struct mp_seek_preview_opts {
    bool enabled;           /* --seek-preview=auto|no */
    uint32_t max_dim;       /* --seek-preview-size=64..640 (default 280) */
    size_t max_tiles;       /* --seek-preview-cache=8..512 (default 160) */
    size_t max_ram_bytes;   /* hard RAM ceiling in bytes (default 24 MiB) */
    int32_t network_policy; /* --seek-preview-network: 0=auto, 1=cached, 2=no */
} mp_seek_preview_opts_t;

mp_seek_preview_ctx_t *mp_seek_preview_init(const mp_seek_preview_opts_t *opts);
size_t mp_seek_preview_attach_vtt(mp_seek_preview_ctx_t *ctx, const char *vtt, size_t len);
mpvx_status_t mp_seek_preview_store_tile(
    mp_seek_preview_ctx_t *ctx,
    double ts_secs,
    uint32_t width,
    uint32_t height,
    const uint8_t *tile_bytes,
    size_t tile_len
);
/*
 * Native zero-Lua hover resolver:
 * Resolves hover timestamp through Rust 4-tier engine (RAM LRU -> Storyboard -> Demux/Spool -> Worker).
 * Returns MPVX_OK and fills `out_res` with tier, sprite crop (x,y,w,h), or RAM tile metadata.
 */
mpvx_status_t mp_seek_preview_on_hover(
    mp_seek_preview_ctx_t *ctx,
    double hover_ts_secs,
    bool is_network_stream,
    bool in_demux_or_spool_cache,
    mpvx_preview_result_t *out_res
);
void mp_seek_preview_uninit(mp_seek_preview_ctx_t *ctx);
int64_t mp_seek_preview_copy_tile(mp_seek_preview_ctx_t *ctx, double timestamp,
                                  uint8_t *out, size_t capacity);

#endif /* MPV_SEEK_PREVIEW_NATIVE_H */
