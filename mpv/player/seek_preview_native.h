/*
 * mpv/player/seek_preview_native.h
 * Native C11 + Rust 4-Tier Hover Seek-Preview Controller (Zero Lua, Zero Double-Player).
 */
#ifndef MPV_SEEK_PREVIEW_NATIVE_H
#define MPV_SEEK_PREVIEW_NATIVE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include "mpvx.h"

typedef struct mp_seek_preview_opts {
    bool enabled;
    uint32_t max_dim;
    size_t max_tiles;
    size_t max_ram_bytes;
    int32_t network_policy; /* 0=auto, 1=storyboard-only, 2=off */
} mp_seek_preview_opts_t;

typedef struct mp_seek_preview_ctx mp_seek_preview_ctx_t;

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
int64_t mp_seek_preview_copy_storyboard_uri(mp_seek_preview_ctx_t *ctx, double timestamp,
                                            char *out, size_t capacity);
bool mp_seek_preview_decode_frame(const char *path, double ts_secs, uint32_t max_dim,
                                  uint8_t **out_jpeg, size_t *out_len,
                                  uint32_t *out_w, uint32_t *out_h);

#endif /* MPV_SEEK_PREVIEW_NATIVE_H */
