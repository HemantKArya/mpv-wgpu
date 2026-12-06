#pragma once

#include <stdbool.h>
#include <stdint.h>

#include "mpv_wgpu.h"
#include "video/out/vo.h"

struct wgpu_platform_ctx;

struct wgpu_platform_ctx *wgpu_platform_init(struct vo *vo, bool probing,
                                             bool want_alpha);
struct wgpu_platform_ctx *wgpu_platform_init_headless(struct vo *vo);
void wgpu_platform_uninit(struct wgpu_platform_ctx *pctx);
bool wgpu_platform_reconfig(struct wgpu_platform_ctx *pctx, uint32_t *out_w, uint32_t *out_h);
int wgpu_platform_control(struct wgpu_platform_ctx *pctx, int *events, int request, void *arg);
bool wgpu_platform_check_visible(struct wgpu_platform_ctx *pctx);
void wgpu_platform_swap_buffers(struct wgpu_platform_ctx *pctx);
void wgpu_platform_get_vsync(struct wgpu_platform_ctx *pctx, struct vo_vsync_info *info);
void wgpu_platform_wakeup(struct wgpu_platform_ctx *pctx);
void wgpu_platform_wait_events(struct wgpu_platform_ctx *pctx, int64_t until_time_ns);
void wgpu_platform_set_color(struct wgpu_platform_ctx *pctx, struct mp_image_params *params);
MpvWgpuSurfaceDesc wgpu_platform_surface_desc(struct wgpu_platform_ctx *pctx);
const char *wgpu_platform_name(struct wgpu_platform_ctx *pctx);

#if HAVE_COCOA && HAVE_SWIFT
struct wgpu_platform_ctx *wgpu_platform_mac_init(struct vo *vo, bool want_alpha);
void wgpu_platform_mac_uninit(struct wgpu_platform_ctx *pctx);
bool wgpu_platform_mac_reconfig(struct wgpu_platform_ctx *pctx, uint32_t *out_w, uint32_t *out_h,
                                bool want_alpha);
int wgpu_platform_mac_control(struct wgpu_platform_ctx *pctx, int *events, int request, void *arg);
bool wgpu_platform_mac_check_visible(struct wgpu_platform_ctx *pctx);
void wgpu_platform_mac_swap_buffers(struct wgpu_platform_ctx *pctx);
void wgpu_platform_mac_get_vsync(struct wgpu_platform_ctx *pctx, struct vo_vsync_info *info);
MpvWgpuSurfaceDesc wgpu_platform_mac_surface_desc(struct wgpu_platform_ctx *pctx);
#endif
