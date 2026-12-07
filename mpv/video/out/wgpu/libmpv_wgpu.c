#include <stdlib.h>
#include <string.h>
#include <libavutil/pixfmt.h>

#include "config.h"
#include "common/common.h"
#include "common/msg.h"
#include "mpv/render_wgpu.h"
#include "options/m_config.h"
#include "sub/osd.h"
#include "video/csputils.h"
#include "video/fmt-conversion.h"
#include "video/mp_image.h"
#include "video/out/libmpv.h"
#include "mpv_wgpu.h"

extern const struct m_sub_options wgpu_conf;

struct priv {
    MpvWgpuContext *wgpu;
    struct osd_state *osd;
    struct mp_image_params src_params;
    struct mp_rect src_rc, dst_rc;
    struct mp_osd_res osd_rc;
    uint64_t last_frame_id;
    bool have_frame;
    bool is_headless;
    int width, height;
    MpvWgpuOsdQuad *osd_quads;
    size_t osd_quads_cap;
};

static MpvWgpuPixelFormat map_fmt(int imgfmt)
{
    switch (imgfmt) {
    case IMGFMT_RGBA:   return MPV_WGPU_FMT_RGBA8;
    case IMGFMT_BGRA:   return MPV_WGPU_FMT_BGRA8;
    case IMGFMT_RGB0:   return MPV_WGPU_FMT_RGB0;
    case IMGFMT_BGR0:   return MPV_WGPU_FMT_BGR0;
    case IMGFMT_Y8:     return MPV_WGPU_FMT_GRAY8;
    case IMGFMT_Y16:    return MPV_WGPU_FMT_GRAY16;
    case IMGFMT_NV12:   return MPV_WGPU_FMT_NV12;
    case IMGFMT_P010:   return MPV_WGPU_FMT_P010;
    case IMGFMT_420P:   return MPV_WGPU_FMT_YUV420P;
    case IMGFMT_444P:   return MPV_WGPU_FMT_YUV444P;
    default:            break;
    }
    switch (imgfmt2pixfmt(imgfmt)) {
    case AV_PIX_FMT_NV21:       return MPV_WGPU_FMT_NV21;
    case AV_PIX_FMT_P016:       return MPV_WGPU_FMT_P016;
    case AV_PIX_FMT_YUV422P:    return MPV_WGPU_FMT_YUV422P;
    case AV_PIX_FMT_YUV420P10:  return MPV_WGPU_FMT_YUV420P10;
    case AV_PIX_FMT_YUV420P12:  return MPV_WGPU_FMT_YUV420P12;
    case AV_PIX_FMT_YUV420P16:  return MPV_WGPU_FMT_YUV420P16;
    case AV_PIX_FMT_YUV422P10:  return MPV_WGPU_FMT_YUV422P10;
    case AV_PIX_FMT_YUV444P10:  return MPV_WGPU_FMT_YUV444P10;
    default:                    return MPV_WGPU_FMT_UNKNOWN;
    }
}

static MpvWgpuColorSpace map_csp(const struct mp_image_params *p)
{
    MpvWgpuColorSpace cs = {0};
    switch (p->repr.sys) {
    case PL_COLOR_SYSTEM_BT_601:     cs.matrix = MPV_WGPU_MATRIX_BT601; break;
    case PL_COLOR_SYSTEM_BT_709:     cs.matrix = MPV_WGPU_MATRIX_BT709; break;
    case PL_COLOR_SYSTEM_BT_2020_NC: cs.matrix = MPV_WGPU_MATRIX_BT2020_NCL; break;
    case PL_COLOR_SYSTEM_BT_2020_C:  cs.matrix = MPV_WGPU_MATRIX_BT2020_CL; break;
    case PL_COLOR_SYSTEM_RGB:        cs.matrix = MPV_WGPU_MATRIX_RGB; break;
    default:                         cs.matrix = MPV_WGPU_MATRIX_AUTO; break;
    }
    cs.levels = (p->repr.levels == PL_COLOR_LEVELS_FULL)
                    ? MPV_WGPU_LEVELS_FULL
                    : MPV_WGPU_LEVELS_LIMITED;
    switch (p->color.primaries) {
    case PL_COLOR_PRIM_BT_709:     cs.primaries = MPV_WGPU_PRIM_BT709; break;
    case PL_COLOR_PRIM_BT_2020:    cs.primaries = MPV_WGPU_PRIM_BT2020; break;
    case PL_COLOR_PRIM_DISPLAY_P3: cs.primaries = MPV_WGPU_PRIM_DISPLAY_P3; break;
    default:                       cs.primaries = MPV_WGPU_PRIM_AUTO; break;
    }
    switch (p->color.transfer) {
    case PL_COLOR_TRC_SRGB:   cs.transfer = MPV_WGPU_TRC_SRGB; break;
    case PL_COLOR_TRC_LINEAR: cs.transfer = MPV_WGPU_TRC_LINEAR; break;
    case PL_COLOR_TRC_PQ:     cs.transfer = MPV_WGPU_TRC_PQ; break;
    case PL_COLOR_TRC_HLG:    cs.transfer = MPV_WGPU_TRC_HLG; break;
    default:                  cs.transfer = MPV_WGPU_TRC_BT1886; break;
    }
    cs.bit_depth = p->repr.bits.color_depth > 0 ? (uint32_t)p->repr.bits.color_depth : 8;
    cs.max_luma = p->color.hdr.max_luma;
    return cs;
}

static int init(struct render_backend *ctx, mpv_render_param *params)
{
    char *api = get_mpv_render_param(params, MPV_RENDER_PARAM_API_TYPE, NULL);
    if (!api)
        return MPV_ERROR_INVALID_PARAMETER;
    if (strcmp(api, MPV_RENDER_API_TYPE_WGPU) != 0)
        return MPV_ERROR_NOT_IMPLEMENTED;

    ctx->priv = talloc_zero(NULL, struct priv);
    struct priv *p = ctx->priv;

    mpv_wgpu_init_params *init_p =
        get_mpv_render_param(params, MPV_RENDER_PARAM_WGPU_INIT_PARAMS, NULL);

    MpvWgpuConfig cfg = {
        .backend = init_p ? (MpvWgpuBackend)init_p->backend : MPV_WGPU_BACKEND_AUTO,
        .power_pref = init_p ? (MpvWgpuPowerPref)init_p->power_pref : MPV_WGPU_POWER_AUTO,
        .hdr_mode = init_p ? (MpvWgpuHdrMode)init_p->hdr_mode : MPV_WGPU_HDR_AUTO,
        .width = (init_p && init_p->width > 0) ? (uint32_t)init_p->width : 1280,
        .height = (init_p && init_p->height > 0) ? (uint32_t)init_p->height : 720,
        .allow_software = init_p ? (init_p->allow_software != 0) : true,
        .vsync = true,
        .zero_copy = true,
    };
    MpvWgpuSurfaceDesc sdesc = {
        .kind = init_p ? (MpvWgpuSurfaceKind)init_p->surface_kind : MPV_WGPU_SURFACE_HEADLESS,
        .display = init_p ? init_p->display : NULL,
        .window = init_p ? init_p->window : NULL,
    };

    p->is_headless = (sdesc.kind == MPV_WGPU_SURFACE_HEADLESS);
    p->width = (int)cfg.width;
    p->height = (int)cfg.height;
    p->wgpu = mpv_wgpu_create(&cfg, &sdesc);
    if (!p->wgpu) {
        MP_ERR(ctx, "libmpv wgpu init failed: %s\n", mpv_wgpu_last_error());
        return MPV_ERROR_UNSUPPORTED;
    }

    ctx->driver_caps = VO_CAP_ROTATE90 | VO_CAP_VFLIP;
    return 0;
}

static bool check_format(struct render_backend *ctx, int imgfmt)
{
    return map_fmt(imgfmt) != MPV_WGPU_FMT_UNKNOWN;
}

static void reconfig(struct render_backend *ctx, struct mp_image_params *params)
{
    struct priv *p = ctx->priv;
    if (params)
        p->src_params = *params;
}

static void reset(struct render_backend *ctx)
{
    struct priv *p = ctx->priv;
    p->have_frame = false;
    p->last_frame_id = 0;
}

static void update_external(struct render_backend *ctx, struct vo *vo)
{
    struct priv *p = ctx->priv;
    p->osd = vo ? vo->osd : NULL;
}

static void resize(struct render_backend *ctx, struct mp_rect *src,
                   struct mp_rect *dst, struct mp_osd_res *osd)
{
    struct priv *p = ctx->priv;
    p->src_rc = *src;
    p->dst_rc = *dst;
    p->osd_rc = *osd;
}

static int get_target_size(struct render_backend *ctx, mpv_render_param *params,
                           int *out_w, int *out_h)
{
    struct priv *p = ctx->priv;
    mpv_wgpu_target *tgt = get_mpv_render_param(params, MPV_RENDER_PARAM_WGPU_TARGET, NULL);
    if (tgt && tgt->width > 0 && tgt->height > 0) {
        *out_w = tgt->width;
        *out_h = tgt->height;
    } else {
        *out_w = p->width;
        *out_h = p->height;
    }
    return 0;
}

static void push_osd(struct priv *p, double pts)
{
    if (!p->osd) {
        mpv_wgpu_clear_osd(p->wgpu);
        return;
    }
    static const bool formats[SUBBITMAP_COUNT] = {
        [SUBBITMAP_LIBASS] = true,
        [SUBBITMAP_BGRA]   = true,
    };
    struct sub_bitmap_list *list = osd_render(p->osd, p->osd_rc, pts, 0, formats);
    if (!list) {
        mpv_wgpu_clear_osd(p->wgpu);
        return;
    }
    for (int i = 0; i < list->num_items; i++) {
        struct sub_bitmaps *sb = list->items[i];
        int idx = sb->render_index;
        if (idx < 0 || idx >= MPV_WGPU_MAX_OSD_PARTS)
            continue;
        if (sb->num_parts == 0 || !sb->packed) {
            MpvWgpuOsdPart empty = { .format = MPV_WGPU_OSD_EMPTY };
            mpv_wgpu_update_osd_part(p->wgpu, (uint32_t)idx, &empty);
            continue;
        }
        if ((size_t)sb->num_parts > p->osd_quads_cap) {
            p->osd_quads_cap = (size_t)sb->num_parts;
            MP_TARRAY_GROW(p, p->osd_quads, p->osd_quads_cap);
        }
        MpvWgpuOsdFormat fmt = (sb->format == SUBBITMAP_LIBASS)
                                   ? MPV_WGPU_OSD_LIBASS_A8
                                   : MPV_WGPU_OSD_BGRA_PREMUL;
        for (int q = 0; q < sb->num_parts; q++) {
            struct sub_bitmap *b = &sb->parts[q];
            uint32_t col = 0xFFFFFFFFu;
            if (sb->format == SUBBITMAP_LIBASS) {
                uint32_t c = b->libass.color;
                col = (c & 0xffffff00u) | (0xffu - (c & 0xffu));
            }
            p->osd_quads[q] = (MpvWgpuOsdQuad){
                .dst_x = b->x, .dst_y = b->y,
                .dst_w = b->dw, .dst_h = b->dh,
                .src_x = b->src_x, .src_y = b->src_y,
                .src_w = b->w, .src_h = b->h,
                .color_rgba = col,
            };
        }
        MpvWgpuOsdPart part = {
            .format = fmt,
            .change_id = (uint64_t)sb->change_id,
            .atlas_data = sb->packed->planes[0],
            .atlas_w = (uint32_t)sb->packed_w,
            .atlas_h = (uint32_t)sb->packed_h,
            .atlas_stride = (uint32_t)sb->packed->stride[0],
            .quads = p->osd_quads,
            .num_quads = (uint32_t)sb->num_parts,
        };
        mpv_wgpu_update_osd_part(p->wgpu, (uint32_t)idx, &part);
    }
    talloc_free(list);
}

static int render(struct render_backend *ctx, mpv_render_param *params,
                  struct vo_frame *frame)
{
    struct priv *p = ctx->priv;
    mpv_wgpu_target *tgt = get_mpv_render_param(params, MPV_RENDER_PARAM_WGPU_TARGET, NULL);

    int tw = (tgt && tgt->width > 0) ? tgt->width : p->width;
    int th = (tgt && tgt->height > 0) ? tgt->height : p->height;

    if (frame->current) {
        if (!frame->repeat || frame->frame_id != p->last_frame_id || !p->have_frame) {
            struct mp_image *src = frame->current;
            MpvWgpuPixelFormat fmt = map_fmt(src->imgfmt);
            if (fmt != MPV_WGPU_FMT_UNKNOWN) {
                MpvWgpuFrameDesc fd = {
                    .format = fmt,
                    .width = (uint32_t)src->w,
                    .height = (uint32_t)src->h,
                    .num_planes = (uint32_t)src->num_planes,
                    .color = map_csp(&src->params),
                };
                for (int i = 0; i < src->num_planes && i < 4; i++) {
                    fd.planes[i] = src->planes[i];
                    fd.strides[i] = (uint32_t)abs(src->stride[i]);
                }
                if (mpv_wgpu_upload_frame(p->wgpu, &fd)) {
                    p->last_frame_id = frame->frame_id;
                    p->have_frame = true;
                }
            }
        }
    } else {
        p->have_frame = false;
    }

    push_osd(p, frame->current ? frame->current->pts : 0.0);

    bool flip_y = GET_MPV_RENDER_PARAM(params, MPV_RENDER_PARAM_FLIP_Y, int, 0) != 0;
    int depth = GET_MPV_RENDER_PARAM(params, MPV_RENDER_PARAM_DEPTH, int, 0);

    MpvWgpuRenderParams rparams = {
        .target_w = (uint32_t)tw,
        .target_h = (uint32_t)th,
        .src_rect = { p->src_rc.x0, p->src_rc.y0, p->src_rc.x1, p->src_rc.y1 },
        .dst_rect = { p->dst_rc.x0, p->dst_rc.y0, p->dst_rc.x1, p->dst_rc.y1 },
        .rotate_deg = p->src_params.rotate,
        .vflip = p->src_params.vflip ^ flip_y,
        .bg_rgba = {0.0f, 0.0f, 0.0f, 1.0f},
        .scale_algo = MPV_WGPU_SCALE_BICUBIC,
        .tone_map = MPV_WGPU_TONEMAP_AUTO,
        .dither_depth = (float)depth,
        .equalizer = {0.0f, 1.0f, 1.0f, 0.0f, 1.0f},
        .has_frame = p->have_frame,
    };

    if (tgt && tgt->out_rgba) {
        size_t row_bytes = (size_t)tw * 4;
        size_t stride = tgt->out_stride ? tgt->out_stride : row_bytes;
        if (stride == row_bytes) {
            if (!mpv_wgpu_screenshot(p->wgpu, &rparams, (uint32_t)tw, (uint32_t)th,
                                     tgt->out_rgba, row_bytes * (size_t)th))
                return MPV_ERROR_GENERIC;
        } else {
            uint8_t *tmp = talloc_array(NULL, uint8_t, row_bytes * (size_t)th);
            bool ok = mpv_wgpu_screenshot(p->wgpu, &rparams, (uint32_t)tw, (uint32_t)th,
                                          tmp, row_bytes * (size_t)th);
            if (ok) {
                for (int y = 0; y < th; y++)
                    memcpy((uint8_t *)tgt->out_rgba + (size_t)y * stride,
                           tmp + (size_t)y * row_bytes, row_bytes);
            }
            talloc_free(tmp);
            if (!ok)
                return MPV_ERROR_GENERIC;
        }
        return 0;
    }

    if (!p->is_headless) {
        mpv_wgpu_resize(p->wgpu, (uint32_t)tw, (uint32_t)th);
        if (!mpv_wgpu_render(p->wgpu, &rparams))
            return MPV_ERROR_GENERIC;
        mpv_wgpu_present(p->wgpu);
        return 0;
    }

    return MPV_ERROR_INVALID_PARAMETER;
}

static void destroy(struct render_backend *ctx)
{
    struct priv *p = ctx->priv;
    if (p && p->wgpu) {
        mpv_wgpu_destroy(p->wgpu);
        p->wgpu = NULL;
    }
}

#if defined(_WIN32)
#  if defined(_MSC_VER)
#    pragma comment(linker, "/export:mpv_wgpu_create")
#    pragma comment(linker, "/export:mpv_wgpu_destroy")
#    pragma comment(linker, "/export:mpv_wgpu_render")
#    pragma comment(linker, "/export:mpv_wgpu_version")
#    pragma comment(linker, "/export:mpv_net_version")
#  else
__asm__(
    ".section .drectve,\"yn\"\n"
    ".ascii \" -export:mpv_wgpu_create -export:mpv_wgpu_destroy -export:mpv_wgpu_render -export:mpv_wgpu_version -export:mpv_net_version \"\n"
);
#  endif
#endif

const struct render_backend_fns render_backend_wgpu = {
    .renderer = MPV_RENDER_API_TYPE_WGPU,
    .init = init,
    .check_format = check_format,
    .reconfig = reconfig,
    .reset = reset,
    .update_external = update_external,
    .resize = resize,
    .get_target_size = get_target_size,
    .render = render,
    .destroy = destroy,
};
