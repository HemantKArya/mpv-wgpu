/*
 * Copyright 2009, 2012 Uoti Urpala
 *
 * This file is part of mpv.
 */

#include <stdlib.h>

#include "mpv_talloc.h"
#include "bitmap_packer.h"
#include "mpv_wgpu.h"
#include "common/common.h"

void packer_reset(struct bitmap_packer *packer)
{
    struct bitmap_packer old = *packer;
    *packer = (struct bitmap_packer) {
        .w_max = old.w_max,
        .h_max = old.h_max,
    };
    talloc_free_children(packer);
}

void packer_get_bb(struct bitmap_packer *packer, struct pos out_bb[2])
{
    out_bb[0] = (struct pos) {0};
    out_bb[1] = (struct pos) {packer->used_width, packer->used_height};
}

int packer_pack(struct bitmap_packer *packer)
{
    if (!packer || packer->count == 0)
        return 0;

    static_assert(sizeof(struct pos) == sizeof(MpvWgpuPackPos),
                  "struct pos must match MpvWgpuPackPos ABI");

    return mpv_wgpu_pack_rects((MpvWgpuPackPos *)packer->in,
                               (MpvWgpuPackPos *)packer->result,
                               packer->count,
                               &packer->w,
                               &packer->h,
                               packer->w_max,
                               packer->h_max,
                               packer->padding,
                               &packer->used_width,
                               &packer->used_height);
}

void packer_set_size(struct bitmap_packer *packer, int size)
{
    packer->count = size;
    if (size <= packer->asize)
        return;
    packer->asize = MPMAX(packer->asize * 2, size);
    talloc_free(packer->result);
    packer->in = talloc_realloc(packer, packer->in, struct pos, packer->asize);
    packer->result = talloc_array_ptrtype(packer, packer->result, packer->asize);
}
