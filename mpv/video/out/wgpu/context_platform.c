#include <stdlib.h>

#include "config.h"
#include "common/common.h"
#include "common/msg.h"
#include "video/mp_image.h"
#include "video/out/present_sync.h"
#include "video/out/vo.h"

#if HAVE_WAYLAND
#include "video/out/wayland_common.h"
#endif

#if HAVE_X11
#include "video/out/x11_common.h"
#endif

#if HAVE_WIN32_DESKTOP
#include "video/out/w32_common.h"
EXTERN_C IMAGE_DOS_HEADER __ImageBase;
#define HINST_THISCOMPONENT ((HINSTANCE)&__ImageBase)
#endif

#if HAVE_ANDROID
#include "video/out/android_common.h"
#endif

#include "context_platform.h"

enum platform_kind {
    PLAT_NONE = 0,
    PLAT_HEADLESS,
    PLAT_WAYLAND,
    PLAT_X11,
    PLAT_WIN32,
    PLAT_MAC,
    PLAT_ANDROID,
};

struct wgpu_platform_ctx {
    enum platform_kind kind;
    struct vo *vo;
    bool want_alpha;
    struct wgpu_platform_ctx *mac_impl;
};

struct wgpu_platform_ctx *wgpu_platform_init(struct vo *vo, bool probing, bool want_alpha)
{
    struct wgpu_platform_ctx *p = talloc_zero(NULL, struct wgpu_platform_ctx);
    p->vo = vo;
    p->want_alpha = want_alpha;

#if HAVE_COCOA && HAVE_SWIFT
    p->mac_impl = wgpu_platform_mac_init(vo, want_alpha);
    if (p->mac_impl) {
        p->kind = PLAT_MAC;
        return p;
    }
#endif

#if HAVE_WIN32_DESKTOP
    if (vo_w32_init(vo)) {
        if (want_alpha)
            vo_w32_set_transparency(vo, true);
        p->kind = PLAT_WIN32;
        return p;
    }
#endif

#if HAVE_WAYLAND
    if (vo_wayland_init(vo)) {
        p->kind = PLAT_WAYLAND;
        return p;
    }
#endif

#if HAVE_X11
    if (vo_x11_init(vo)) {
        if (vo_x11_create_vo_window(vo, NULL, "mpvwgpu")) {
            p->kind = PLAT_X11;
            return p;
        }
        vo_x11_uninit(vo);
    }
#endif

#if HAVE_ANDROID
    if (vo_android_init(vo)) {
        p->kind = PLAT_ANDROID;
        return p;
    }
#endif

    if (!probing)
        MP_ERR(vo, "No supported native windowing backend could be initialized for vo_wgpu.\n");
    talloc_free(p);
    return NULL;
}

struct wgpu_platform_ctx *wgpu_platform_init_headless(struct vo *vo)
{
    struct wgpu_platform_ctx *p = talloc_zero(NULL, struct wgpu_platform_ctx);
    p->vo = vo;
    p->kind = PLAT_HEADLESS;
    return p;
}

void wgpu_platform_uninit(struct wgpu_platform_ctx *p)
{
    if (!p)
        return;

    switch (p->kind) {
#if HAVE_COCOA && HAVE_SWIFT
    case PLAT_MAC:
        wgpu_platform_mac_uninit(p->mac_impl);
        break;
#endif
#if HAVE_WIN32_DESKTOP
    case PLAT_WIN32:
        vo_w32_uninit(p->vo);
        break;
#endif
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        vo_wayland_uninit(p->vo);
        break;
#endif
#if HAVE_X11
    case PLAT_X11:
        vo_x11_uninit(p->vo);
        break;
#endif
#if HAVE_ANDROID
    case PLAT_ANDROID:
        vo_android_uninit(p->vo);
        break;
#endif
    default:
        break;
    }
    talloc_free(p);
}

bool wgpu_platform_reconfig(struct wgpu_platform_ctx *p, uint32_t *out_w, uint32_t *out_h)
{
    *out_w = p->vo->dwidth > 0 ? (uint32_t)p->vo->dwidth : 1;
    *out_h = p->vo->dheight > 0 ? (uint32_t)p->vo->dheight : 1;

    switch (p->kind) {
    case PLAT_HEADLESS:
        if (p->vo->dwidth <= 0 || p->vo->dheight <= 0) {
            p->vo->dwidth = p->vo->params ? p->vo->params->w : 1280;
            p->vo->dheight = p->vo->params ? p->vo->params->h : 720;
        }
        *out_w = p->vo->dwidth > 0 ? (uint32_t)p->vo->dwidth : 1280;
        *out_h = p->vo->dheight > 0 ? (uint32_t)p->vo->dheight : 720;
        return true;
#if HAVE_COCOA && HAVE_SWIFT
    case PLAT_MAC:
        return wgpu_platform_mac_reconfig(p->mac_impl, out_w, out_h, p->want_alpha);
#endif
#if HAVE_WIN32_DESKTOP
    case PLAT_WIN32:
        vo_w32_config(p->vo);
        *out_w = p->vo->dwidth > 0 ? (uint32_t)p->vo->dwidth : 1;
        *out_h = p->vo->dheight > 0 ? (uint32_t)p->vo->dheight : 1;
        return true;
#endif
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        if (!vo_wayland_reconfig(p->vo))
            return false;
        *out_w = p->vo->dwidth > 0 ? (uint32_t)p->vo->dwidth : 1;
        *out_h = p->vo->dheight > 0 ? (uint32_t)p->vo->dheight : 1;
        return true;
#endif
#if HAVE_X11
    case PLAT_X11:
        vo_x11_config_vo_window(p->vo);
        *out_w = p->vo->dwidth > 0 ? (uint32_t)p->vo->dwidth : 1;
        *out_h = p->vo->dheight > 0 ? (uint32_t)p->vo->dheight : 1;
        return true;
#endif
#if HAVE_ANDROID
    case PLAT_ANDROID: {
        int w = 0, h = 0;
        if (!vo_android_surface_size(p->vo, &w, &h))
            return false;
        *out_w = w > 0 ? (uint32_t)w : 1;
        *out_h = h > 0 ? (uint32_t)h : 1;
        return true;
    }
#endif
    default:
        return false;
    }
}

int wgpu_platform_control(struct wgpu_platform_ctx *p, int *events, int request, void *arg)
{
    switch (p->kind) {
#if HAVE_COCOA && HAVE_SWIFT
    case PLAT_MAC:
        return wgpu_platform_mac_control(p->mac_impl, events, request, arg);
#endif
#if HAVE_WIN32_DESKTOP
    case PLAT_WIN32:
        return vo_w32_control(p->vo, events, request, arg);
#endif
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        return vo_wayland_control(p->vo, events, request, arg);
#endif
#if HAVE_X11
    case PLAT_X11:
        return vo_x11_control(p->vo, events, request, arg);
#endif
    default:
        return VO_NOTIMPL;
    }
}

bool wgpu_platform_check_visible(struct wgpu_platform_ctx *p)
{
    switch (p->kind) {
#if HAVE_COCOA && HAVE_SWIFT
    case PLAT_MAC:
        return wgpu_platform_mac_check_visible(p->mac_impl);
#endif
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        return vo_wayland_check_visible(p->vo);
#endif
#if HAVE_X11
    case PLAT_X11:
        return vo_x11_check_visible(p->vo);
#endif
    default:
        return true;
    }
}

void wgpu_platform_swap_buffers(struct wgpu_platform_ctx *p)
{
    switch (p->kind) {
#if HAVE_COCOA && HAVE_SWIFT
    case PLAT_MAC:
        wgpu_platform_mac_swap_buffers(p->mac_impl);
        break;
#endif
#if HAVE_WAYLAND
    case PLAT_WAYLAND: {
        struct vo_wayland_state *wl = p->vo->wl;
        if (wl->use_present)
            present_sync_swap(wl->present);
        if (wl->opts->wl_internal_vsync >= 1)
            vo_wayland_wait_frame(wl);
        break;
    }
#endif
#if HAVE_X11
    case PLAT_X11:
        if (p->vo->x11->use_present)
            present_sync_swap(p->vo->x11->present);
        break;
#endif
    default:
        break;
    }
}

void wgpu_platform_get_vsync(struct wgpu_platform_ctx *p, struct vo_vsync_info *info)
{
    switch (p->kind) {
#if HAVE_COCOA && HAVE_SWIFT
    case PLAT_MAC:
        wgpu_platform_mac_get_vsync(p->mac_impl, info);
        break;
#endif
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        if (p->vo->wl->use_present)
            present_sync_get_info(p->vo->wl->present, info);
        break;
#endif
#if HAVE_X11
    case PLAT_X11:
        if (p->vo->x11->use_present)
            present_sync_get_info(p->vo->x11->present, info);
        break;
#endif
    default:
        break;
    }
}

void wgpu_platform_wakeup(struct wgpu_platform_ctx *p)
{
    if (!p)
        return;
    switch (p->kind) {
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        vo_wayland_wakeup(p->vo);
        break;
#endif
#if HAVE_X11
    case PLAT_X11:
        vo_x11_wakeup(p->vo);
        break;
#endif
    default:
        break;
    }
}

void wgpu_platform_wait_events(struct wgpu_platform_ctx *p, int64_t until_time_ns)
{
    if (!p) {
        vo_wait_default(NULL, until_time_ns);
        return;
    }
    switch (p->kind) {
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        vo_wayland_wait_events(p->vo, until_time_ns);
        break;
#endif
#if HAVE_X11
    case PLAT_X11:
        vo_x11_wait_events(p->vo, until_time_ns);
        break;
#endif
    default:
        vo_wait_default(p->vo, until_time_ns);
        break;
    }
}

void wgpu_platform_set_color(struct wgpu_platform_ctx *p, struct mp_image_params *params)
{
#if HAVE_WAYLAND
    if (p->kind == PLAT_WAYLAND)
        vo_wayland_handle_color(p->vo->wl, params);
#else
    (void)p;
    (void)params;
#endif
}

MpvWgpuSurfaceDesc wgpu_platform_surface_desc(struct wgpu_platform_ctx *p)
{
    MpvWgpuSurfaceDesc desc = { .kind = MPV_WGPU_SURFACE_HEADLESS };
    if (!p)
        return desc;

    switch (p->kind) {
#if HAVE_COCOA && HAVE_SWIFT
    case PLAT_MAC:
        return wgpu_platform_mac_surface_desc(p->mac_impl);
#endif
#if HAVE_WIN32_DESKTOP
    case PLAT_WIN32:
        desc.kind = MPV_WGPU_SURFACE_WIN32;
        desc.display = (void *)HINST_THISCOMPONENT;
        desc.window = (void *)vo_w32_hwnd(p->vo);
        return desc;
#endif
#if HAVE_WAYLAND
    case PLAT_WAYLAND:
        desc.kind = MPV_WGPU_SURFACE_WAYLAND;
        desc.display = (void *)p->vo->wl->display;
        desc.window = (void *)p->vo->wl->surface;
        return desc;
#endif
#if HAVE_X11
    case PLAT_X11:
        desc.kind = MPV_WGPU_SURFACE_XLIB;
        desc.display = (void *)p->vo->x11->display;
        desc.window = (void *)(uintptr_t)p->vo->x11->window;
        return desc;
#endif
#if HAVE_ANDROID
    case PLAT_ANDROID:
        desc.kind = MPV_WGPU_SURFACE_ANDROID;
        desc.window = (void *)vo_android_native_window(p->vo);
        return desc;
#endif
    default:
        return desc;
    }
}

const char *wgpu_platform_name(struct wgpu_platform_ctx *p)
{
    if (!p)
        return "none";
    switch (p->kind) {
    case PLAT_WAYLAND: return "wayland";
    case PLAT_X11:     return "x11";
    case PLAT_WIN32:   return "win32";
    case PLAT_MAC:     return "cocoa";
    case PLAT_ANDROID: return "android";
    default:           return "headless";
    }
}
