#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>

#include "config.h"
#include "common/common.h"
#include "common/msg.h"
#include "osdep/mac/swift.h"
#include "context_platform.h"

struct wgpu_platform_ctx {
    struct vo *vo;
    MacCommon *vo_mac;
};

struct wgpu_platform_ctx *wgpu_platform_mac_init(struct vo *vo, bool want_alpha)
{
    if (!NSApp) {
        MP_ERR(vo, "Failed to initialize macOS wgpu context: NSApplication not initialized.\n");
        return NULL;
    }
    struct wgpu_platform_ctx *p = talloc_zero(NULL, struct wgpu_platform_ctx);
    p->vo = vo;
    p->vo_mac = [[MacCommon alloc] init:vo];
    if (!p->vo_mac) {
        talloc_free(p);
        return NULL;
    }
    (void)want_alpha;
    return p;
}

void wgpu_platform_mac_uninit(struct wgpu_platform_ctx *p)
{
    if (!p)
        return;
    if (p->vo_mac)
        [p->vo_mac uninit:p->vo];
    talloc_free(p);
}

bool wgpu_platform_mac_reconfig(struct wgpu_platform_ctx *p, uint32_t *out_w, uint32_t *out_h,
                                bool want_alpha)
{
    if (![p->vo_mac config:p->vo])
        return false;
    [p->vo_mac updateWithAlpha:want_alpha];
    if (p->vo_mac.window) {
        CGSize sz = p->vo_mac.window.framePixel.size;
        *out_w = sz.width > 0 ? (uint32_t)sz.width : 1;
        *out_h = sz.height > 0 ? (uint32_t)sz.height : 1;
    }
    return true;
}

int wgpu_platform_mac_control(struct wgpu_platform_ctx *p, int *events, int request, void *arg)
{
    return [p->vo_mac control:p->vo events:events request:request data:arg];
}

bool wgpu_platform_mac_check_visible(struct wgpu_platform_ctx *p)
{
    return [p->vo_mac isVisible];
}

void wgpu_platform_mac_swap_buffers(struct wgpu_platform_ctx *p)
{
    [p->vo_mac swapBuffer];
}

void wgpu_platform_mac_get_vsync(struct wgpu_platform_ctx *p, struct vo_vsync_info *info)
{
    [p->vo_mac fillVsyncWithInfo:info];
}

MpvWgpuSurfaceDesc wgpu_platform_mac_surface_desc(struct wgpu_platform_ctx *p)
{
    return (MpvWgpuSurfaceDesc){
        .kind = MPV_WGPU_SURFACE_METAL,
        .display = NULL,
        .window = (__bridge void *)p->vo_mac.layer,
    };
}
