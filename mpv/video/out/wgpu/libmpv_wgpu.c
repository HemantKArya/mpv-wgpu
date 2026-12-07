#include <math.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#include <libavutil/hwcontext.h>
#include <libavutil/pixfmt.h>

#include "config.h"
#include "common/common.h"
#include "common/msg.h"
#include "misc/bstr.h"
#include "mpv/render_wgpu.h"
#include "options/m_config.h"
#include "options/path.h"
#include "stream/stream.h"
#include "sub/osd.h"
#include "video/csputils.h"
#include "video/fmt-conversion.h"
#include "video/hwdec.h"
#include "video/mp_image.h"
#include "video/out/libmpv.h"
#include "mpv_wgpu.h"
#include "wgpu_opts.h"

#if HAVE_HWCONTEXT_DRM
#include <libavutil/hwcontext_drm.h>
#endif

struct priv {
    MpvWgpuContext *wgpu;
    struct mp_log *log;
    struct mpv_global *global;
    struct m_config_cache *opts_cache;
    struct wgpu_opts *opts;
    struct mp_csp_equalizer_state *eq;
    struct osd_state *osd;
    struct mp_image_params src_params;
    struct mp_rect src_rc, dst_rc;
    struct mp_osd_res osd_rc;
    struct mp_image *tmp_sw_frame;
    char *loaded_shader_path;
    uint64_t last_frame_id;
    double last_pts;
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

static void reload_user_shader_if_changed(struct priv *p)
{
    const char *req = (p->opts && p->opts->shader_path && p->opts->shader_path[0])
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

static void sync_opts(struct priv *p)
{
    if (!p->opts_cache)
        return;
    if (m_config_cache_update(p->opts_cache)) {
        mpv_wgpu_set_vsync(p->wgpu, p->opts->vsync);
        reload_user_shader_if_changed(p);
    }
}

static MpvWgpuRenderParams build_render_params(struct priv *p, int tw, int th,
                                               struct vo_frame *frame,
                                               bool flip_y, int depth)
{
    struct mp_csp_params eqp = MP_CSP_PARAMS_DEFAULTS;
    if (p->eq)
        mp_csp_equalizer_state_get(p->eq, &eqp);

    struct m_color bg = p->opts ? p->opts->background_color
                                : (struct m_color){0, 0, 0, 255};
    float interp_factor = 1.0f;
    bool interpolation = p->opts && p->opts->interpolation;
    if (interpolation && frame && frame->ideal_frame_duration > 0.0 && !frame->still) {
        double frac = frame->vsync_offset / frame->ideal_frame_duration;
        if (isfinite(frac))
            interp_factor = (float)MPCLAMP(frac, 0.0, 1.0);
    }

    return (MpvWgpuRenderParams){
        .target_w = tw > 0 ? (uint32_t)tw : 1,
        .target_h = th > 0 ? (uint32_t)th : 1,
        .src_rect = { p->src_rc.x0, p->src_rc.y0, p->src_rc.x1, p->src_rc.y1 },
        .dst_rect = { p->dst_rc.x0, p->dst_rc.y0, p->dst_rc.x1, p->dst_rc.y1 },
        .rotate_deg = p->src_params.rotate,
        .vflip = p->src_params.vflip ^ flip_y,
        .bg_rgba = { bg.r / 255.0f, bg.g / 255.0f, bg.b / 255.0f, bg.a / 255.0f },
        .scale_algo = p->opts ? (MpvWgpuScaleAlgo)p->opts->scale_algo : MPV_WGPU_SCALE_BICUBIC,
        .tone_map = p->opts ? (MpvWgpuToneMap)p->opts->tone_map : MPV_WGPU_TONEMAP_AUTO,
        .deband = p->opts ? p->opts->deband : false,
        .deband_threshold = p->opts ? p->opts->deband_threshold : 48.0f,
        .deband_range = p->opts ? p->opts->deband_range : 16.0f,
        .deband_iterations = p->opts ? p->opts->deband_iterations : 1,
        .dither_depth = (float)depth,
        .target_peak_nits = 0.0f,
        .equalizer = {
            .brightness = eqp.brightness,
            .contrast = eqp.contrast,
            .saturation = eqp.saturation,
            .hue = eqp.hue,
            .gamma = eqp.gamma,
        },
        .has_frame = p->have_frame,
        .interpolation = interpolation,
        .interp_factor = interp_factor,
        .hdr_compute_peak = p->opts ? p->opts->hdr_compute_peak : true,
    };
}

static bool upload_mp_image(struct priv *p, struct mp_image *img)
{
    struct mp_image *src = img;
    MpvWgpuZeroCopyDesc zc = { .kind = MPV_WGPU_ZC_NONE };
    bool allow_zc = p->opts ? p->opts->zero_copy : true;

    if (img->fmt.flags & MP_IMGFLAG_HWACCEL) {
#if HAVE_HWCONTEXT_DRM
        if (img->imgfmt == IMGFMT_DRMPRIME && allow_zc) {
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
        if (zc.kind == MPV_WGPU_ZC_NONE && img->imgfmt == IMGFMT_VIDEOTOOLBOX && allow_zc) {
            zc.kind = MPV_WGPU_ZC_IOSURFACE;
            zc.native_handle = (void *)img->planes[3];
        }
#endif
#if HAVE_D3D_HWACCEL
        if (zc.kind == MPV_WGPU_ZC_NONE && img->imgfmt == IMGFMT_D3D11 && allow_zc) {
            zc.kind = MPV_WGPU_ZC_DXGI_HANDLE;
            zc.native_handle = (void *)img->planes[0];
            zc.offsets[0] = (uint32_t)(uintptr_t)img->planes[1];
        }
#endif
        if (zc.kind == MPV_WGPU_ZC_NONE) {
            mp_image_unrefp(&p->tmp_sw_frame);
            p->tmp_sw_frame = mp_image_hw_download(img, NULL);
            if (!p->tmp_sw_frame) {
                MP_ERR(p, "Failed downloading hwdec frame for libmpv_wgpu.\n");
                return false;
            }
            src = p->tmp_sw_frame;
        }
    }

    int target_fmt = src->params.hw_subfmt ? src->params.hw_subfmt : src->imgfmt;
    MpvWgpuPixelFormat fmt = map_fmt(target_fmt);
    if (fmt == MPV_WGPU_FMT_UNKNOWN) {
        MP_ERR(p, "Unsupported pixel format %s for libmpv_wgpu.\n", mp_imgfmt_to_name(target_fmt));
        return false;
    }

    MpvWgpuFrameDesc fd = {
        .format = fmt,
        .width = (uint32_t)src->w,
        .height = (uint32_t)src->h,
        .num_planes = (uint32_t)src->num_planes,
        .color = map_csp(&src->params),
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
    p->src_params = src->params;
    return true;
}

static void push_osd_ex(struct priv *p, struct mp_osd_res res, double pts, int flags)
{
    if (!p->osd) {
        mpv_wgpu_clear_osd(p->wgpu);
        return;
    }
    static const bool formats[SUBBITMAP_COUNT] = {
        [SUBBITMAP_LIBASS] = true,
        [SUBBITMAP_BGRA]   = true,
    };
    struct sub_bitmap_list *list = osd_render(p->osd, res, pts, flags, formats);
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

    for (int i = 0; i < MPV_WGPU_MAX_OSD_PARTS; i++) {
        if (!seen[i]) {
            MpvWgpuOsdPart empty = { .format = MPV_WGPU_OSD_EMPTY };
            mpv_wgpu_update_osd_part(p->wgpu, (uint32_t)i, &empty);
        }
    }
    talloc_free(list);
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
    p->log = ctx->log;
    p->global = ctx->global;
    p->opts_cache = m_config_cache_alloc(p, ctx->global, &wgpu_conf);
    p->opts = p->opts_cache->opts;
    p->eq = mp_csp_equalizer_create(p, ctx->global);

    mpv_wgpu_init_params *init_p =
        get_mpv_render_param(params, MPV_RENDER_PARAM_WGPU_INIT_PARAMS, NULL);

    MpvWgpuConfig cfg = {
        .backend = init_p ? (MpvWgpuBackend)init_p->backend : (MpvWgpuBackend)p->opts->backend,
        .power_pref = init_p ? (MpvWgpuPowerPref)init_p->power_pref : (MpvWgpuPowerPref)p->opts->power_pref,
        .hdr_mode = init_p ? (MpvWgpuHdrMode)init_p->hdr_mode : (MpvWgpuHdrMode)p->opts->hdr_mode,
        .width = (init_p && init_p->width > 0) ? (uint32_t)init_p->width : 1280,
        .height = (init_p && init_p->height > 0) ? (uint32_t)init_p->height : 720,
        .allow_software = init_p ? (init_p->allow_software != 0) : p->opts->allow_sw,
        .vsync = p->opts->vsync,
        .debug = p->opts->debug,
        .zero_copy = p->opts->zero_copy,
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

    reload_user_shader_if_changed(p);
    ctx->driver_caps = VO_CAP_ROTATE90 | VO_CAP_VFLIP;
    return 0;
}

static bool check_format(struct render_backend *ctx, int imgfmt)
{
    if (map_fmt(imgfmt) != MPV_WGPU_FMT_UNKNOWN)
        return true;
    struct mp_imgfmt_desc desc = mp_imgfmt_get_desc(imgfmt);
    return (desc.flags & MP_IMGFLAG_HWACCEL) != 0;
}

static int set_parameter(struct render_backend *ctx, mpv_render_param param)
{
    return MPV_ERROR_NOT_IMPLEMENTED;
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
    mp_image_unrefp(&p->tmp_sw_frame);
}

static void update_external(struct render_backend *ctx, struct vo *vo)
{
    struct priv *p = ctx->priv;
    p->osd = vo ? vo->osd : NULL;
    sync_opts(p);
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

static void screenshot(struct render_backend *ctx, struct vo_frame *frame,
                       struct voctrl_screenshot *args)
{
    struct priv *p = ctx->priv;
    int sw = args->scaled ? (p->width > 0 ? p->width : p->src_params.w) : p->src_params.w;
    int sh = args->scaled ? (p->height > 0 ? p->height : p->src_params.h) : p->src_params.h;
    if (sw <= 0 || sh <= 0 || !p->have_frame)
        return;

    struct mp_image *img = mp_image_alloc(IMGFMT_RGBA, sw, sh);
    if (!img)
        return;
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
            args->scaled ? p->osd_rc : osd_res_from_image_params(&p->src_params);
        push_osd_ex(p, sres, p->last_pts, osd_flags);
    }

    MpvWgpuRenderParams rparams = build_render_params(p, sw, sh, frame, false, 8);
    if (!args->scaled) {
        rparams.src_rect = (MpvWgpuRect){0, 0, p->src_params.w, p->src_params.h};
        rparams.dst_rect = (MpvWgpuRect){0, 0, sw, sh};
    }

    size_t row_bytes = (size_t)sw * 4;
    size_t stride = (size_t)abs(img->stride[0]);
    if (mpv_wgpu_screenshot_strided(p->wgpu, &rparams, (uint32_t)sw, (uint32_t)sh,
                                    img->planes[0], stride, stride * (size_t)sh)) {
        args->res = img;
    } else {
        talloc_free(img);
    }

    push_osd_ex(p, p->osd_rc, p->last_pts, 0);
    (void)row_bytes;
}

static void perfdata(struct render_backend *ctx, struct voctrl_performance_data *out)
{
    struct priv *p = ctx->priv;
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
}

static int render(struct render_backend *ctx, mpv_render_param *params,
                  struct vo_frame *frame)
{
    struct priv *p = ctx->priv;
    sync_opts(p);

    mpv_wgpu_target *tgt = get_mpv_render_param(params, MPV_RENDER_PARAM_WGPU_TARGET, NULL);
    int tw = (tgt && tgt->width > 0) ? tgt->width : p->width;
    int th = (tgt && tgt->height > 0) ? tgt->height : p->height;
    p->width = tw;
    p->height = th;

    if (frame->current) {
        if (!frame->repeat || frame->frame_id != p->last_frame_id || !p->have_frame) {
            if (upload_mp_image(p, frame->current)) {
                p->last_frame_id = frame->frame_id;
                p->have_frame = true;
            }
        }
        p->last_pts = frame->current->pts;
    } else {
        p->have_frame = false;
        p->last_pts = 0.0;
    }

    push_osd_ex(p, p->osd_rc, p->last_pts, 0);

    bool flip_y = GET_MPV_RENDER_PARAM(params, MPV_RENDER_PARAM_FLIP_Y, int, 0) != 0;
    int depth = GET_MPV_RENDER_PARAM(params, MPV_RENDER_PARAM_DEPTH, int, 0);

    MpvWgpuRenderParams rparams = build_render_params(p, tw, th, frame, flip_y, depth);

    if (tgt && tgt->out_rgba) {
        size_t row_bytes = (size_t)tw * 4;
        size_t stride = tgt->out_stride ? tgt->out_stride : row_bytes;
        if (!mpv_wgpu_screenshot_strided(p->wgpu, &rparams, (uint32_t)tw, (uint32_t)th,
                                         (uint8_t *)tgt->out_rgba, stride,
                                         stride * (size_t)th))
            return MPV_ERROR_GENERIC;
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
    if (!p)
        return;
    mp_image_unrefp(&p->tmp_sw_frame);
    if (p->wgpu) {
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
    .set_parameter = set_parameter,
    .reconfig = reconfig,
    .reset = reset,
    .screenshot = screenshot,
    .perfdata = perfdata,
    .update_external = update_external,
    .resize = resize,
    .get_target_size = get_target_size,
    .render = render,
    .destroy = destroy,
};
