/* Copyright (C) 2026 mpvwgpu contributors
 *
 * Permission to use, copy, modify, and/or distribute this software for any
 * purpose with or without fee is hereby granted, provided that the above
 * copyright notice and this permission notice appear in all copies.
 *
 * THE SOFTWARE IS PROVIDED "AS IS" AND THE AUTHOR DISCLAIMS ALL WARRANTIES
 * WITH REGARD TO THIS SOFTWARE INCLUDING ALL IMPLIED WARRANTIES OF
 * MERCHANTABILITY AND FITNESS. IN NO EVENT SHALL THE AUTHOR BE LIABLE FOR
 * ANY SPECIAL, DIRECT, INDIRECT, OR CONSEQUENTIAL DAMAGES OR ANY DAMAGES
 * WHATSOEVER RESULTING FROM LOSS OF USE, DATA OR PROFITS, WHETHER IN AN
 * ACTION OF CONTRACT, NEGLIGENCE OR OTHER TORTIOUS ACTION, ARISING OUT OF
 * OR IN CONNECTION WITH THE USE OR PERFORMANCE OF THIS SOFTWARE.
 */

#ifndef MPV_CLIENT_API_RENDER_WGPU_H_
#define MPV_CLIENT_API_RENDER_WGPU_H_

#include <stddef.h>
#include <stdint.h>
#include "render.h"

#ifdef __cplusplus
extern "C" {
#endif

/**
 * Value for MPV_RENDER_PARAM_API_TYPE to select the wgpu renderer.
 */
#define MPV_RENDER_API_TYPE_WGPU "wgpu"

/**
 * Parameters for initializing the wgpu libmpv render backend.
 * Passed via MPV_RENDER_PARAM_WGPU_INIT_PARAMS (optional; defaults to headless auto).
 */
typedef struct mpv_wgpu_init_params {
    /** Backend selection: 0=auto, 1=vulkan, 2=metal, 3=dx12, 4=gl */
    int backend;
    /** Power preference: 0=auto, 1=low-power, 2=high-performance */
    int power_pref;
    /** Optional native surface kind: 0=headless/offscreen, 1=wayland, 2=xlib, 3=win32, 4=metal, 5=android */
    int surface_kind;
    void *display;
    void *window;
    int width;
    int height;
    int allow_software;
    int hdr_mode;
} mpv_wgpu_init_params;

/**
 * Target specification passed to mpv_render_context_render() via
 * MPV_RENDER_PARAM_WGPU_TARGET.
 */
typedef struct mpv_wgpu_target {
    int width;
    int height;
    /**
     * Optional RGBA8 CPU output buffer (if non-NULL, the GPU-rendered frame +
     * subtitles/OSD is read back into out_rgba; if NULL, renders to the surface
     * configured at init time).
     */
    void *out_rgba;
    size_t out_stride;
} mpv_wgpu_target;

#ifdef __cplusplus
}
#endif

#endif /* MPV_CLIENT_API_RENDER_WGPU_H_ */
