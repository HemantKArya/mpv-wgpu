#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavutil/hwcontext.h>
#include <libavutil/pixfmt.h>

#include "config.h"
#include "common/common.h"
#include "common/global.h"
#include "common/msg.h"
#include "misc/bstr.h"
#include "options/m_config.h"
#include "options/m_option.h"
#include "options/path.h"
#include "stream/stream.h"
#include "sub/osd.h"
#include "video/csputils.h"
#include "video/fmt-conversion.h"
#include "video/hwdec.h"
#include "video/mp_image.h"
#include "video/mp_image_pool.h"
#include "video/out/vo.h"

#if HAVE_HWCONTEXT_DRM
#include <libavutil/hwcontext_drm.h>
#endif

#include "mpv_wgpu.h"
#include "wgpu/context_platform.h"
#include "wgpu/wgpu_opts.h"

#define OPT_BASE_STRUCT struct wgpu_opts
const struct m_sub_options wgpu_conf = {
    .opts = (const struct m_option[]) {
        {"wgpu-backend", OPT_CHOICE(backend,
            {"auto",   MPV_WGPU_BACKEND_AUTO},
            {"vulkan", MPV_WGPU_BACKEND_VULKAN},
            {"metal",  MPV_WGPU_BACKEND_METAL},
            {"dx12",   MPV_WGPU_BACKEND_DX12},
            {"gl",     MPV_WGPU_BACKEND_GL})},
        {"wgpu-power", OPT_CHOICE(power_pref,
            {"auto",             MPV_WGPU_POWER_AUTO},
            {"low-power",        MPV_WGPU_POWER_LOW},
            {"high-performance", MPV_WGPU_POWER_HIGH})},
        {"wgpu-scale", OPT_CHOICE(scale_algo,
            {"bilinear",         MPV_WGPU_SCALE_BILINEAR},
            {"bicubic",          MPV_WGPU_SCALE_BICUBIC},
            {"mitchell",         MPV_WGPU_SCALE_MITCHELL},
            {"lanczos",          MPV_WGPU_SCALE_LANCZOS3},
            {"spline36",         MPV_WGPU_SCALE_LANCZOS3},
            {"ewa_lanczos",      MPV_WGPU_SCALE_LANCZOS3},
            {"ewa_lanczossharp", MPV_WGPU_SCALE_LANCZOS3},
            {"catmull_rom",      MPV_WGPU_SCALE_BICUBIC},
            {"robidoux",         MPV_WGPU_SCALE_BICUBIC})},
        {"wgpu-tone-mapping", OPT_CHOICE(tone_map,
            {"auto",      MPV_WGPU_TONEMAP_AUTO},
            {"bt.2390",   MPV_WGPU_TONEMAP_BT2390},
            {"bt.2446a",  MPV_WGPU_TONEMAP_BT2390},
            {"st2094-40", MPV_WGPU_TONEMAP_BT2390},
            {"spline",    MPV_WGPU_TONEMAP_SPLINE},
            {"reinhard",  MPV_WGPU_TONEMAP_REINHARD},
            {"mobius",    MPV_WGPU_TONEMAP_MOBIUS},
            {"hable",     MPV_WGPU_TONEMAP_HABLE},
            {"clip",      MPV_WGPU_TONEMAP_CLIP},
            {"linear",    MPV_WGPU_TONEMAP_CLIP})},
        {"wgpu-hdr", OPT_CHOICE(hdr_mode,
            {"auto", MPV_WGPU_HDR_AUTO},
            {"no",   MPV_WGPU_HDR_DISABLE},
            {"yes",  MPV_WGPU_HDR_ENABLE})},
        {"wgpu-deband", OPT_BOOL(deband)},
        {"wgpu-deband-threshold", OPT_FLOAT(deband_threshold), M_RANGE(0, 4096)},
        {"wgpu-deband-range", OPT_FLOAT(deband_range), M_RANGE(1, 64)},
        {"wgpu-deband-iterations", OPT_INT(deband_iterations), M_RANGE(1, 4)},
        {"wgpu-allow-sw", OPT_BOOL(allow_sw)},
        {"wgpu-vsync", OPT_BOOL(vsync)},
        {"wgpu-zero-copy", OPT_BOOL(zero_copy)},
        {"wgpu-debug", OPT_BOOL(debug)},
        {"wgpu-headless", OPT_BOOL(headless)},
        {"wgpu-interpolation", OPT_BOOL(interpolation)},
        {"wgpu-hdr-compute-peak", OPT_BOOL(hdr_compute_peak)},
        {"wgpu-shader", OPT_STRING(shader_path)},
        {"background-color", OPT_COLOR(background_color)},
        /* Legacy vo_gpu/vo_gpu_next option aliases for drop-in mpv compatibility */
        {"scale", OPT_ALIAS("wgpu-scale")},
        {"tone-mapping", OPT_ALIAS("wgpu-tone-mapping")},
        {"deband", OPT_ALIAS("wgpu-deband")},
        {"deband-threshold", OPT_ALIAS("wgpu-deband-threshold")},
        {"deband-range", OPT_ALIAS("wgpu-deband-range")},
        {"deband-iterations", OPT_ALIAS("wgpu-deband-iterations")},
        {"interpolation", OPT_ALIAS("wgpu-interpolation")},
        {"hdr-compute-peak", OPT_ALIAS("wgpu-hdr-compute-peak")},
        {0}
    },
    .size = sizeof(struct wgpu_opts),
    .defaults = &(const struct wgpu_opts){
        .backend = MPV_WGPU_BACKEND_AUTO,
        .power_pref = MPV_WGPU_POWER_AUTO,
        .scale_algo = MPV_WGPU_SCALE_BICUBIC,
        .tone_map = MPV_WGPU_TONEMAP_AUTO,
        .hdr_mode = MPV_WGPU_HDR_AUTO,
        .deband = false,
        .deband_threshold = 48.0f,
        .deband_range = 16.0f,
        .deband_iterations = 1,
        .allow_sw = true,
        .vsync = true,
        .zero_copy = true,
        .debug = false,
        .interpolation = false,
        .hdr_compute_peak = true,
        .background_color = {0, 0, 0, 255},
    },
    .change_flags = UPDATE_VIDEO,
};

struct priv {
    struct mp_log *log;
    struct mpv_global *global;
    struct m_config_cache *opts_cache;
    struct wgpu_opts *opts;
    struct mp_csp_equalizer_state *eq;
    struct wgpu_platform_ctx *pctx;
    MpvWgpuContext *wgpu;
    uint64_t last_frame_id;
    double last_pts;
    bool have_frame;
    struct mp_rect src_rect, dst_rect;
    struct mp_osd_res osd_res;
    struct mp_image_params cur_params;
    struct mp_image *tmp_sw_frame;
    char *loaded_shader_path;
    MpvWgpuOsdQuad *osd_quads;
    size_t osd_quads_cap;
};

static MpvWgpuPixelFormat map_imgfmt(int imgfmt)
{
    switch (imgfmt) {
    case IMGFMT_RGBA:       return MPV_WGPU_FMT_RGBA8;
    case IMGFMT_BGRA:       return MPV_WGPU_FMT_BGRA8;
    case IMGFMT_RGB0:       return MPV_WGPU_FMT_RGB0;
    case IMGFMT_BGR0:       return MPV_WGPU_FMT_BGR0;
    case IMGFMT_Y8:         return MPV_WGPU_FMT_GRAY8;
    case IMGFMT_Y16:        return MPV_WGPU_FMT_GRAY16;
    case IMGFMT_NV12:       return MPV_WGPU_FMT_NV12;
    case IMGFMT_P010:       return MPV_WGPU_FMT_P010;
    case IMGFMT_420P:       return MPV_WGPU_FMT_YUV420P;
    case IMGFMT_444P:       return MPV_WGPU_FMT_YUV444P;
    default:                break;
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

static MpvWgpuColorSpace map_colorspace(const struct mp_image_params *p)
{
    MpvWgpuColorSpace cs = {0};
    switch (p->repr.sys) {
    case PL_COLOR_SYSTEM_BT_601:     cs.matrix = MPV_WGPU_MATRIX_BT601; break;
    case PL_COLOR_SYSTEM_BT_709:     cs.matrix = MPV_WGPU_MATRIX_BT709; break;
    case PL_COLOR_SYSTEM_BT_2020_NC: cs.matrix = MPV_WGPU_MATRIX_BT2020_NCL; break;
    case PL_COLOR_SYSTEM_BT_2020_C:  cs.matrix = MPV_WGPU_MATRIX_BT2020_CL; break;
    case PL_COLOR_SYSTEM_SMPTE_240M: cs.matrix = MPV_WGPU_MATRIX_SMPTE240M; break;
    case PL_COLOR_SYSTEM_RGB:        cs.matrix = MPV_WGPU_MATRIX_RGB; break;
    case PL_COLOR_SYSTEM_XYZ:        cs.matrix = MPV_WGPU_MATRIX_XYZ; break;
    default:                         cs.matrix = MPV_WGPU_MATRIX_AUTO; break;
    }
    cs.levels = (p->repr.levels == PL_COLOR_LEVELS_FULL)
                    ? MPV_WGPU_LEVELS_FULL
                    : MPV_WGPU_LEVELS_LIMITED;
    switch (p->color.primaries) {
    case PL_COLOR_PRIM_BT_709:     cs.primaries = MPV_WGPU_PRIM_BT709; break;
    case PL_COLOR_PRIM_BT_601_525: cs.primaries = MPV_WGPU_PRIM_BT601_525; break;
    case PL_COLOR_PRIM_BT_601_625: cs.primaries = MPV_WGPU_PRIM_BT601_625; break;
    case PL_COLOR_PRIM_BT_2020:    cs.primaries = MPV_WGPU_PRIM_BT2020; break;
    case PL_COLOR_PRIM_DISPLAY_P3: cs.primaries = MPV_WGPU_PRIM_DISPLAY_P3; break;
    default:                       cs.primaries = MPV_WGPU_PRIM_AUTO; break;
    }
    switch (p->color.transfer) {
    case PL_COLOR_TRC_BT_1886: cs.transfer = MPV_WGPU_TRC_BT1886; break;
    case PL_COLOR_TRC_SRGB:    cs.transfer = MPV_WGPU_TRC_SRGB; break;
    case PL_COLOR_TRC_LINEAR:  cs.transfer = MPV_WGPU_TRC_LINEAR; break;
    case PL_COLOR_TRC_PQ:      cs.transfer = MPV_WGPU_TRC_PQ; break;
    case PL_COLOR_TRC_HLG:     cs.transfer = MPV_WGPU_TRC_HLG; break;
    case PL_COLOR_TRC_GAMMA22: cs.transfer = MPV_WGPU_TRC_GAMMA22; break;
    case PL_COLOR_TRC_GAMMA28: cs.transfer = MPV_WGPU_TRC_GAMMA28; break;
    default:                   cs.transfer = MPV_WGPU_TRC_AUTO; break;
    }
    switch (p->chroma_location) {
    case PL_CHROMA_CENTER:   cs.chroma_location = MPV_WGPU_CHROMA_CENTER; break;
    case PL_CHROMA_TOP_LEFT: cs.chroma_location = MPV_WGPU_CHROMA_TOP_LEFT; break;
    default:                 cs.chroma_location = MPV_WGPU_CHROMA_LEFT; break;
    }
    cs.bit_depth = p->repr.bits.color_depth > 0 ? (uint32_t)p->repr.bits.color_depth : 8;
    cs.max_luma = p->color.hdr.max_luma;
    cs.min_luma = p->color.hdr.min_luma;
    cs.max_cll = p->color.hdr.max_cll;
    cs.max_fall = p->color.hdr.max_fall;
    return cs;
}

static MpvWgpuRenderParams build_render_params(struct vo *vo, struct priv *p,
                                               struct vo_frame *frame, bool has_frame)
{
    struct m_color bg = p->opts->background_color;
    struct mp_csp_params eqp = MP_CSP_PARAMS_DEFAULTS;
    if (p->eq)
        mp_csp_equalizer_state_get(p->eq, &eqp);

    float interp_factor = 1.0f;
    if (p->opts->interpolation && frame && frame->ideal_frame_duration > 0.0 && !frame->still) {
        double frac = frame->vsync_offset / frame->ideal_frame_duration;
        if (isfinite(frac))
            interp_factor = (float)MPCLAMP(frac, 0.0, 1.0);
    }

    return (MpvWgpuRenderParams){
        .target_w = vo->dwidth > 0 ? (uint32_t)vo->dwidth : 1,
        .target_h = vo->dheight > 0 ? (uint32_t)vo->dheight : 1,
        .src_rect = { p->src_rect.x0, p->src_rect.y0, p->src_rect.x1, p->src_rect.y1 },
        .dst_rect = { p->dst_rect.x0, p->dst_rect.y0, p->dst_rect.x1, p->dst_rect.y1 },
        .rotate_deg = p->cur_params.rotate,
        .vflip = p->cur_params.vflip,
        .bg_rgba = { bg.r / 255.0f, bg.g / 255.0f, bg.b / 255.0f, bg.a / 255.0f },
        .scale_algo = (MpvWgpuScaleAlgo)p->opts->scale_algo,
        .tone_map = (MpvWgpuToneMap)p->opts->tone_map,
        .deband = p->opts->deband,
        .deband_threshold = p->opts->deband_threshold,
        .deband_range = p->opts->deband_range,
        .deband_iterations = p->opts->deband_iterations,
        .dither_depth = 0.0f,
        .target_peak_nits = 0.0f,
        .equalizer = {
            .brightness = eqp.brightness,
            .contrast = eqp.contrast,
            .saturation = eqp.saturation,
            .hue = eqp.hue,
            .gamma = eqp.gamma,
        },
        .has_frame = has_frame,
        .interpolation = p->opts->interpolation,
        .interp_factor = interp_factor,
        .hdr_compute_peak = p->opts->hdr_compute_peak,
    };
}

static void upload_osd_ex(struct vo *vo, struct priv *p, struct mp_osd_res res,
                          double pts, int flags)
{
    static const bool formats[SUBBITMAP_COUNT] = {
        [SUBBITMAP_LIBASS] = true,
        [SUBBITMAP_BGRA]   = true,
    };
    struct sub_bitmap_list *list = osd_render(vo->osd, res, pts, flags, formats);
    if (!list) {
        mpv_wgpu_clear_osd(p->wgpu);
        return;
    }

    bool seen[MPV_WGPU_MAX_OSD_PARTS] = {0};
    for (int i = 0; i < list->num_items; i++) {
        struct sub_bitmaps *sb = list->items[i];
        int idx = sb->render_index;
        if (idx < 0 || idx >= MPV_WGPU_MAX_OSD_PARTS)
            continue;
        seen[idx] = true;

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
                uint32_t a = 0xffu - (c & 0xffu);
                col = (c & 0xffffff00u) | a;
            }
            p->osd_quads[q] = (MpvWgpuOsdQuad){
                .dst_x = b->x,
                .dst_y = b->y,
                .dst_w = b->dw,
                .dst_h = b->dh,
                .src_x = b->src_x,
                .src_y = b->src_y,
                .src_w = b->w,
                .src_h = b->h,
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

    for (int i = 0; i < MPV_WGPU_MAX_OSD_PARTS; i++) {
        if (!seen[i]) {
            MpvWgpuOsdPart empty = { .format = MPV_WGPU_OSD_EMPTY };
            mpv_wgpu_update_osd_part(p->wgpu, (uint32_t)i, &empty);
        }
    }
    talloc_free(list);
}

static bool upload_mp_image(struct priv *p, struct mp_image *img)
{
    struct mp_image *src = img;
    MpvWgpuZeroCopyDesc zc = { .kind = MPV_WGPU_ZC_NONE };

    if (img->fmt.flags & MP_IMGFLAG_HWACCEL) {
#if HAVE_HWCONTEXT_DRM
        if (img->imgfmt == IMGFMT_DRMPRIME && p->opts->zero_copy) {
            const AVDRMFrameDescriptor *drm = (const AVDRMFrameDescriptor *)img->planes[0];
            if (drm && drm->nb_layers == 1 && drm->layers[0].nb_planes <= 4) {
                zc.kind = MPV_WGPU_ZC_DMABUF;
                zc.num_planes = (uint32_t)drm->layers[0].nb_planes;
                zc.drm_format = drm->layers[0].format;
                for (int i = 0; i < drm->layers[0].nb_planes; i++) {
                    int obj_idx = drm->layers[0].planes[i].object_index;
                    zc.fds[i] = drm->objects[obj_idx].fd;
                    zc.modifiers[i] = drm->objects[obj_idx].format_modifier;
                    zc.offsets[i] = (uint32_t)drm->layers[0].planes[i].offset;
                    zc.strides[i] = (uint32_t)drm->layers[0].planes[i].pitch;
                }
            }
        }
#endif
#if HAVE_COCOA
        if (zc.kind == MPV_WGPU_ZC_NONE && img->imgfmt == IMGFMT_VIDEOTOOLBOX && p->opts->zero_copy) {
            zc.kind = MPV_WGPU_ZC_IOSURFACE;
            zc.native_handle = (void *)img->planes[3];
        }
#endif
#if HAVE_D3D_HWACCEL
        if (zc.kind == MPV_WGPU_ZC_NONE && img->imgfmt == IMGFMT_D3D11 && p->opts->zero_copy) {
            zc.kind = MPV_WGPU_ZC_DXGI_HANDLE;
            zc.native_handle = (void *)img->planes[0];
            zc.offsets[0] = (uint32_t)(uintptr_t)img->planes[1];
        }
#endif
        if (zc.kind == MPV_WGPU_ZC_NONE) {
            mp_image_unrefp(&p->tmp_sw_frame);
            p->tmp_sw_frame = mp_image_hw_download(img, NULL);
            if (!p->tmp_sw_frame) {
                MP_ERR(p, "Failed downloading hwdec frame to CPU for wgpu upload.\n");
                return false;
            }
            src = p->tmp_sw_frame;
        }
    }

    int target_fmt = src->params.hw_subfmt ? src->params.hw_subfmt : src->imgfmt;
    MpvWgpuPixelFormat wgpu_fmt = map_imgfmt(target_fmt);
    if (wgpu_fmt == MPV_WGPU_FMT_UNKNOWN) {
        MP_ERR(p, "Unsupported pixel format %s for vo_wgpu.\n", mp_imgfmt_to_name(target_fmt));
        return false;
    }

    MpvWgpuFrameDesc fd = {
        .format = wgpu_fmt,
        .width = (uint32_t)src->w,
        .height = (uint32_t)src->h,
        .num_planes = (uint32_t)src->num_planes,
        .color = map_colorspace(&src->params),
        .zero_copy = zc,
    };
    for (int i = 0; i < src->num_planes && i < 4; i++) {
        fd.planes[i] = src->planes[i];
        fd.strides[i] = (uint32_t)abs(src->stride[i]);
    }

    if (!mpv_wgpu_upload_frame(p->wgpu, &fd)) {
        MP_ERR(p, "mpv_wgpu_upload_frame failed: %s\n", mpv_wgpu_last_error());
        return false;
    }
    p->cur_params = src->params;
    return true;
}

static bool draw_frame(struct vo *vo, struct vo_frame *frame)
{
    struct priv *p = vo->priv;
    if (!wgpu_platform_check_visible(p->pctx))
        return VO_FALSE;

    if (frame->current) {
        if (!frame->repeat || frame->frame_id != p->last_frame_id || !p->have_frame) {
            if (!upload_mp_image(p, frame->current))
                return VO_FALSE;
            p->last_frame_id = frame->frame_id;
            p->have_frame = true;
        }
    } else {
        p->have_frame = false;
    }

    p->last_pts = frame->current ? frame->current->pts : 0.0;
    if (!frame->repeat || frame->redraw)
        upload_osd_ex(vo, p, p->osd_res, p->last_pts, 0);

    MpvWgpuRenderParams params = build_render_params(vo, p, frame, p->have_frame);
    if (!mpv_wgpu_render(p->wgpu, &params)) {
        MP_ERR(vo, "mpv_wgpu_render failed: %s\n", mpv_wgpu_last_error());
        return VO_FALSE;
    }

    wgpu_platform_set_color(p->pctx, &p->cur_params);
    return VO_TRUE;
}

static void flip_page(struct vo *vo)
{
    struct priv *p = vo->priv;
    mpv_wgpu_present(p->wgpu);
    wgpu_platform_swap_buffers(p->pctx);
}

static void get_vsync(struct vo *vo, struct vo_vsync_info *info)
{
    struct priv *p = vo->priv;
    wgpu_platform_get_vsync(p->pctx, info);
}

static int query_format(struct vo *vo, int format)
{
    if (map_imgfmt(format) != MPV_WGPU_FMT_UNKNOWN)
        return 1;
    struct mp_imgfmt_desc desc = mp_imgfmt_get_desc(format);
    if (desc.flags & MP_IMGFLAG_HWACCEL)
        return 1;
    return 0;
}

static void resize(struct vo *vo)
{
    struct priv *p = vo->priv;
    vo_get_src_dst_rects(vo, &p->src_rect, &p->dst_rect, &p->osd_res);
    if (vo->dwidth > 0 && vo->dheight > 0) {
        mpv_wgpu_resize(p->wgpu, (uint32_t)vo->dwidth, (uint32_t)vo->dheight);
        vo->want_redraw = true;
    }
}

static int reconfig(struct vo *vo, struct mp_image_params *params)
{
    struct priv *p = vo->priv;
    uint32_t w = 1, h = 1;
    if (!wgpu_platform_reconfig(p->pctx, &w, &h))
        return -1;
    if (params)
        p->cur_params = *params;
    mpv_wgpu_resize(p->wgpu, w, h);
    resize(vo);
    return 0;
}

static void reload_user_shader(struct priv *p)
{
    const char *req = (p->opts->shader_path && p->opts->shader_path[0])
                          ? p->opts->shader_path
                          : "";
    const char *cur = p->loaded_shader_path ? p->loaded_shader_path : "";
    if (strcmp(req, cur) == 0)
        return;

    talloc_free(p->loaded_shader_path);
    p->loaded_shader_path = talloc_strdup(p, req);

    if (!req[0]) {
        mpv_wgpu_set_user_shader(p->wgpu, NULL);
        return;
    }
    char *path = mp_get_user_path(NULL, p->global, req);
    if (!path)
        path = talloc_strdup(NULL, req);
    bstr data = stream_read_file(path, NULL, p->global, 1024 * 1024);
    talloc_free(path);
    if (data.len) {
        char *str = bstrto0(NULL, data);
        if (!mpv_wgpu_set_user_shader(p->wgpu, str))
            MP_ERR(p, "Failed compiling user WGSL shader: %s\n", mpv_wgpu_last_error());
        talloc_free(str);
    }
    talloc_free(data.start);
}

static int control(struct vo *vo, uint32_t request, void *data)
{
    struct priv *p = vo->priv;

    switch (request) {
    case VOCTRL_SET_PANSCAN:
        resize(vo);
        return VO_TRUE;
    case VOCTRL_PAUSE:
    case VOCTRL_RESUME:
        return VO_TRUE;
    case VOCTRL_RESET:
        p->have_frame = false;
        p->last_frame_id = 0;
        return VO_TRUE;
    case VOCTRL_UPDATE_RENDER_OPTS:
        m_config_cache_update(p->opts_cache);
        mpv_wgpu_set_vsync(p->wgpu, p->opts->vsync);
        reload_user_shader(p);
        vo->want_redraw = true;
        return VO_TRUE;
    case VOCTRL_PERFORMANCE_DATA: {
        struct voctrl_performance_data *out = data;
        MpvWgpuPerfData perf = {0};
        mpv_wgpu_get_perf(p->wgpu, &perf);
        memset(out, 0, sizeof(*out));
        out->fresh.count = MPMIN((int)perf.count, VO_PASS_PERF_MAX);
        for (int i = 0; i < out->fresh.count; i++) {
            out->fresh.perf[i].last = perf.passes[i].duration_ns;
            out->fresh.perf[i].avg = perf.passes[i].duration_ns;
            out->fresh.perf[i].peak = perf.passes[i].duration_ns;
            out->fresh.perf[i].count = 1;
            snprintf(out->fresh.desc[i], VO_PASS_DESC_MAX_LEN, "%s", perf.passes[i].name);
        }
        return true;
    }
    case VOCTRL_SCREENSHOT: {
        struct voctrl_screenshot *args = data;
        int sw = args->scaled ? vo->dwidth : p->cur_params.w;
        int sh = args->scaled ? vo->dheight : p->cur_params.h;
        if (sw <= 0 || sh <= 0)
            return true;
        struct mp_image *img = mp_image_alloc(IMGFMT_RGBA, sw, sh);
        if (!img)
            return true;
        img->params.color = pl_color_space_srgb;
        img->params.repr.sys = PL_COLOR_SYSTEM_RGB;
        img->params.repr.levels = PL_COLOR_LEVELS_FULL;
        if (!args->subs && !args->osd) {
            mpv_wgpu_clear_osd(p->wgpu);
        } else {
            int osd_flags = (args->subs && args->osd)
                                ? 0
                                : (args->subs ? OSD_DRAW_SUB_ONLY : OSD_DRAW_OSD_ONLY);
            struct mp_osd_res sres =
                args->scaled ? p->osd_res : osd_res_from_image_params(&p->cur_params);
            upload_osd_ex(vo, p, sres, p->last_pts, osd_flags);
        }
        MpvWgpuRenderParams rparams = build_render_params(vo, p, NULL, p->have_frame);
        rparams.target_w = (uint32_t)sw;
        rparams.target_h = (uint32_t)sh;
        if (!args->scaled) {
            rparams.src_rect = (MpvWgpuRect){0, 0, p->cur_params.w, p->cur_params.h};
            rparams.dst_rect = (MpvWgpuRect){0, 0, sw, sh};
        }
        size_t sz = (size_t)sw * (size_t)sh * 4;
        uint8_t *buf = talloc_array(NULL, uint8_t, sz);
        if (mpv_wgpu_screenshot(p->wgpu, &rparams, (uint32_t)sw, (uint32_t)sh, buf, sz)) {
            memcpy_pic(img->planes[0], buf, sw * 4, sh, img->stride[0], sw * 4);
            args->res = img;
        } else {
            talloc_free(img);
        }
        talloc_free(buf);
        upload_osd_ex(vo, p, p->osd_res, p->last_pts, 0);
        return true;
    }
    case VOCTRL_EXTERNAL_RESIZE:
        reconfig(vo, NULL);
        return true;
    }

    int events = 0;
    int r = wgpu_platform_control(p->pctx, &events, request, data);
    if (events & VO_EVENT_RESIZE)
        resize(vo);
    if (events & VO_EVENT_EXPOSE)
        vo->want_redraw = true;
    vo_event(vo, events);
    return r;
}

static void wakeup(struct vo *vo)
{
    struct priv *p = vo->priv;
    wgpu_platform_wakeup(p->pctx);
}

static void wait_events(struct vo *vo, int64_t until_time_ns)
{
    struct priv *p = vo->priv;
    wgpu_platform_wait_events(p->pctx, until_time_ns);
}

static void uninit(struct vo *vo)
{
    struct priv *p = vo->priv;
    mp_image_unrefp(&p->tmp_sw_frame);
    if (p->wgpu) {
        mpv_wgpu_destroy(p->wgpu);
        p->wgpu = NULL;
    }
    if (p->pctx) {
        wgpu_platform_uninit(p->pctx);
        p->pctx = NULL;
    }
}

static int preinit(struct vo *vo)
{
    struct priv *p = vo->priv;
    p->log = vo->log;
    p->global = vo->global;
    p->opts_cache = m_config_cache_alloc(vo, vo->global, &wgpu_conf);
    p->opts = p->opts_cache->opts;
    p->eq = mp_csp_equalizer_create(vo, vo->global);

    p->pctx = p->opts->headless
                  ? wgpu_platform_init_headless(vo)
                  : wgpu_platform_init(vo, vo->probing, false);
    if (!p->pctx)
        return -1;

    MpvWgpuSurfaceDesc sdesc = wgpu_platform_surface_desc(p->pctx);
    MpvWgpuConfig cfg = {
        .backend = (MpvWgpuBackend)p->opts->backend,
        .power_pref = (MpvWgpuPowerPref)p->opts->power_pref,
        .hdr_mode = (MpvWgpuHdrMode)p->opts->hdr_mode,
        .width = vo->dwidth > 0 ? (uint32_t)vo->dwidth : 1280,
        .height = vo->dheight > 0 ? (uint32_t)vo->dheight : 720,
        .allow_software = p->opts->allow_sw,
        .vsync = p->opts->vsync,
        .want_alpha = false,
        .debug = p->opts->debug,
        .zero_copy = p->opts->zero_copy,
    };

    p->wgpu = mpv_wgpu_create(&cfg, &sdesc);
    if (!p->wgpu) {
        MP_MSG(vo, vo->probing ? MSGL_V : MSGL_ERR,
               "Failed creating wgpu context: %s\n", mpv_wgpu_last_error());
        wgpu_platform_uninit(p->pctx);
        p->pctx = NULL;
        return -1;
    }

    MP_VERBOSE(vo, "Initialized vo_wgpu (%s) using adapter '%s' on backend %s\n",
               wgpu_platform_name(p->pctx),
               mpv_wgpu_adapter_name(p->wgpu),
               mpv_wgpu_backend_name(p->wgpu));

    if (p->opts->shader_path && p->opts->shader_path[0])
        reload_user_shader(p);

    return 0;
}

const struct vo_driver video_out_wgpu = {
    .description = "Cross-platform GPU video output (wgpu)",
    .name = "wgpu",
    .caps = VO_CAP_ROTATE90 | VO_CAP_VFLIP,
    .preinit = preinit,
    .query_format = query_format,
    .reconfig = reconfig,
    .control = control,
    .draw_frame = draw_frame,
    .flip_page = flip_page,
    .get_vsync = get_vsync,
    .wait_events = wait_events,
    .wakeup = wakeup,
    .uninit = uninit,
    .priv_size = sizeof(struct priv),
};
