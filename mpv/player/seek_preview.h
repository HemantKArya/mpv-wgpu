/*
 * This file is part of mpv.
 *
 * mpv is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 *
 * mpv is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU Lesser General Public License for more details.
 *
 * You should have received a copy of the GNU Lesser General Public
 * License along with mpv.  If not, see <http://www.gnu.org/licenses/>.
 */

#pragma once

#include <stdbool.h>
#include <stdint.h>
#include "options/m_option.h"

struct MPContext;

enum mp_seek_preview_mode {
    SEEK_PREVIEW_NO = 0,
    SEEK_PREVIEW_AUTO = 1,
    SEEK_PREVIEW_LOCAL = 2,
    SEEK_PREVIEW_CACHED = 3,
    SEEK_PREVIEW_STORYBOARD = 4,
};

enum mp_seek_preview_net_mode {
    SEEK_PREVIEW_NET_NO = 0,
    SEEK_PREVIEW_NET_AUTO = 1,
    SEEK_PREVIEW_NET_CACHED = 2,
};

struct seek_preview_opts {
    int mode;
    int size;
    int cache_tiles;
    int network_mode;
};

extern const struct m_sub_options seek_preview_conf;

void seek_preview_destroy(struct MPContext *mpctx);
void seek_preview_reset(struct MPContext *mpctx);
void seek_preview_poll(struct MPContext *mpctx);

void seek_preview_show(struct MPContext *mpctx, double pts,
                       int x, int y, int w, int h, bool external);

// Copies the last produced preview frame (tight BGRA, no border) into
// talloc_ctx-owned memory. Only meaningful in external-output mode.
bool seek_preview_copy_frame(struct MPContext *mpctx, void *talloc_ctx,
                             uint8_t **data, int *w, int *h, int *stride,
                             double *pts, const char **source);
int64_t seek_preview_get_serial(struct MPContext *mpctx);
void seek_preview_hide(struct MPContext *mpctx);
void seek_preview_storyboard_clear(struct MPContext *mpctx);
void seek_preview_storyboard_add(struct MPContext *mpctx, const char *url,
                                 double duration, int rows, int cols,
                                 int tile_w, int tile_h);

bool seek_preview_is_active(struct MPContext *mpctx);
const char *seek_preview_get_source(struct MPContext *mpctx);
