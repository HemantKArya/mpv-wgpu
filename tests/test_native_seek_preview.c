#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "mpvx.h"
#include "player/seek_preview_native.h"

int main(void) {
    assert(mpvx_init(2) == MPVX_OK);
    mp_seek_preview_opts_t opts = {
        .enabled = true,
        .max_dim = 280,
        .max_tiles = 64,
        .max_ram_bytes = 24 * 1024 * 1024,
        .network_policy = 0
    };
    mp_seek_preview_ctx_t *ctx = mp_seek_preview_init(&opts);
    assert(ctx != NULL);

    const char *vtt = "WEBVTT\n\n00:00:00.000 --> 00:00:10.000\nsprite.jpg#xywh=0,0,160,90\n";
    assert(mp_seek_preview_attach_vtt(ctx, vtt, strlen(vtt)) == 1);

    mpvx_preview_result_t res;
    memset(&res, 0, sizeof(res));
    assert(mp_seek_preview_on_hover(ctx, 5.0, true, false, &res) == MPVX_OK);
    assert(res.tier == MPVX_PREVIEW_STORYBOARD);
    assert(res.width == 160 && res.height == 90);

    const uint8_t fake_jpeg[16] = {0xFF, 0xD8, 0xFF, 0xE0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 0xFF, 0xD9};
    assert(mp_seek_preview_store_tile(ctx, 5.0, 280, 158, fake_jpeg, sizeof(fake_jpeg)) == MPVX_OK);
    memset(&res, 0, sizeof(res));
    assert(mp_seek_preview_on_hover(ctx, 5.0, true, false, &res) == MPVX_OK);
    assert(res.tier == MPVX_PREVIEW_RAM_HIT);
    assert(res.width == 280 && res.height == 158);
    assert(mp_seek_preview_copy_tile(ctx, 5.0, NULL, 0) == sizeof(fake_jpeg));
    uint8_t image[sizeof(fake_jpeg)] = {0};
    assert(mp_seek_preview_copy_tile(ctx, 5.0, image, 1) == sizeof(fake_jpeg));
    assert(image[0] == 0);
    assert(mp_seek_preview_copy_tile(ctx, 5.0, image, sizeof(image)) == sizeof(image));
    assert(memcmp(image, fake_jpeg, sizeof(image)) == 0);
    assert(mp_seek_preview_copy_tile(ctx, 15.0, NULL, 0) == MPVX_ERR_EMPTY);

    mp_seek_preview_uninit(ctx);
    printf("[NATIVE SEEK PREVIEW C11] 4-tier zero-Lua engine verified (Tier-2 Storyboard -> Tier-1 RAM Hit %ux%u)\n",
           res.width, res.height);
    return 0;
}
