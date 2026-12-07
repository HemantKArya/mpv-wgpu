#ifndef MPV_WGPU_H_
#define MPV_WGPU_H_

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define MPV_WGPU_API_VERSION 1
#define MPV_WGPU_MAX_OSD_PARTS 6

typedef enum MpvWgpuBackend {
    MPV_WGPU_BACKEND_AUTO = 0,
    MPV_WGPU_BACKEND_VULKAN = 1,
    MPV_WGPU_BACKEND_METAL = 2,
    MPV_WGPU_BACKEND_DX12 = 3,
    MPV_WGPU_BACKEND_GL = 4,
} MpvWgpuBackend;

typedef enum MpvWgpuPowerPref {
    MPV_WGPU_POWER_AUTO = 0,
    MPV_WGPU_POWER_LOW = 1,
    MPV_WGPU_POWER_HIGH = 2,
} MpvWgpuPowerPref;

typedef enum MpvWgpuPixelFormat {
    MPV_WGPU_FMT_UNKNOWN = 0,
    MPV_WGPU_FMT_RGBA8 = 1,
    MPV_WGPU_FMT_BGRA8 = 2,
    MPV_WGPU_FMT_RGB0 = 3,
    MPV_WGPU_FMT_BGR0 = 4,
    MPV_WGPU_FMT_GRAY8 = 5,
    MPV_WGPU_FMT_GRAY16 = 6,
    MPV_WGPU_FMT_NV12 = 7,
    MPV_WGPU_FMT_NV21 = 8,
    MPV_WGPU_FMT_P010 = 9,
    MPV_WGPU_FMT_P016 = 10,
    MPV_WGPU_FMT_YUV420P = 11,
    MPV_WGPU_FMT_YUV422P = 12,
    MPV_WGPU_FMT_YUV444P = 13,
    MPV_WGPU_FMT_YUV420P10 = 14,
    MPV_WGPU_FMT_YUV420P12 = 15,
    MPV_WGPU_FMT_YUV420P16 = 16,
    MPV_WGPU_FMT_YUV422P10 = 17,
    MPV_WGPU_FMT_YUV444P10 = 18,
} MpvWgpuPixelFormat;

typedef enum MpvWgpuColorMatrix {
    MPV_WGPU_MATRIX_AUTO = 0,
    MPV_WGPU_MATRIX_BT601 = 1,
    MPV_WGPU_MATRIX_BT709 = 2,
    MPV_WGPU_MATRIX_BT2020_NCL = 3,
    MPV_WGPU_MATRIX_BT2020_CL = 4,
    MPV_WGPU_MATRIX_SMPTE240M = 5,
    MPV_WGPU_MATRIX_RGB = 6,
    MPV_WGPU_MATRIX_XYZ = 7,
} MpvWgpuColorMatrix;

typedef enum MpvWgpuColorLevels {
    MPV_WGPU_LEVELS_LIMITED = 0,
    MPV_WGPU_LEVELS_FULL = 1,
} MpvWgpuColorLevels;

typedef enum MpvWgpuColorPrimaries {
    MPV_WGPU_PRIM_AUTO = 0,
    MPV_WGPU_PRIM_BT709 = 1,
    MPV_WGPU_PRIM_BT601_525 = 2,
    MPV_WGPU_PRIM_BT601_625 = 3,
    MPV_WGPU_PRIM_BT2020 = 4,
    MPV_WGPU_PRIM_DISPLAY_P3 = 5,
    MPV_WGPU_PRIM_SRGB = 6,
} MpvWgpuColorPrimaries;

typedef enum MpvWgpuTransfer {
    MPV_WGPU_TRC_AUTO = 0,
    MPV_WGPU_TRC_BT1886 = 1,
    MPV_WGPU_TRC_SRGB = 2,
    MPV_WGPU_TRC_LINEAR = 3,
    MPV_WGPU_TRC_PQ = 4,
    MPV_WGPU_TRC_HLG = 5,
    MPV_WGPU_TRC_GAMMA22 = 6,
    MPV_WGPU_TRC_GAMMA28 = 7,
} MpvWgpuTransfer;

typedef enum MpvWgpuChromaLoc {
    MPV_WGPU_CHROMA_LEFT = 0,
    MPV_WGPU_CHROMA_CENTER = 1,
    MPV_WGPU_CHROMA_TOP_LEFT = 2,
} MpvWgpuChromaLoc;

typedef enum MpvWgpuScaleAlgo {
    MPV_WGPU_SCALE_BILINEAR = 0,
    MPV_WGPU_SCALE_BICUBIC = 1,
    MPV_WGPU_SCALE_MITCHELL = 2,
    MPV_WGPU_SCALE_LANCZOS3 = 3,
} MpvWgpuScaleAlgo;

typedef enum MpvWgpuToneMap {
    MPV_WGPU_TONEMAP_AUTO = 0,
    MPV_WGPU_TONEMAP_BT2390 = 1,
    MPV_WGPU_TONEMAP_SPLINE = 2,
    MPV_WGPU_TONEMAP_REINHARD = 3,
    MPV_WGPU_TONEMAP_MOBIUS = 4,
    MPV_WGPU_TONEMAP_HABLE = 5,
    MPV_WGPU_TONEMAP_CLIP = 6,
} MpvWgpuToneMap;

typedef enum MpvWgpuHdrMode {
    MPV_WGPU_HDR_AUTO = 0,
    MPV_WGPU_HDR_DISABLE = 1,
    MPV_WGPU_HDR_ENABLE = 2,
} MpvWgpuHdrMode;

typedef enum MpvWgpuSurfaceKind {
    MPV_WGPU_SURFACE_HEADLESS = 0,
    MPV_WGPU_SURFACE_WAYLAND = 1,
    MPV_WGPU_SURFACE_XLIB = 2,
    MPV_WGPU_SURFACE_WIN32 = 3,
    MPV_WGPU_SURFACE_METAL = 4,
    MPV_WGPU_SURFACE_ANDROID = 5,
} MpvWgpuSurfaceKind;

typedef enum MpvWgpuOsdFormat {
    MPV_WGPU_OSD_EMPTY = 0,
    MPV_WGPU_OSD_LIBASS_A8 = 1,
    MPV_WGPU_OSD_BGRA_PREMUL = 2,
} MpvWgpuOsdFormat;

typedef enum MpvWgpuZeroCopyKind {
    MPV_WGPU_ZC_NONE = 0,
    MPV_WGPU_ZC_DMABUF = 1,
    MPV_WGPU_ZC_IOSURFACE = 2,
    MPV_WGPU_ZC_DXGI_HANDLE = 3,
    MPV_WGPU_ZC_AHB = 4,
} MpvWgpuZeroCopyKind;

typedef struct MpvWgpuRect {
    int32_t x0;
    int32_t y0;
    int32_t x1;
    int32_t y1;
} MpvWgpuRect;

typedef struct MpvWgpuColorSpace {
    MpvWgpuColorMatrix matrix;
    MpvWgpuColorLevels levels;
    MpvWgpuColorPrimaries primaries;
    MpvWgpuTransfer transfer;
    MpvWgpuChromaLoc chroma_location;
    uint32_t bit_depth;
    float max_luma;
    float min_luma;
    float max_cll;
    float max_fall;
} MpvWgpuColorSpace;

typedef struct MpvWgpuEqualizer {
    float brightness;
    float contrast;
    float saturation;
    float hue;
    float gamma;
} MpvWgpuEqualizer;

typedef struct MpvWgpuConfig {
    MpvWgpuBackend backend;
    MpvWgpuPowerPref power_pref;
    MpvWgpuHdrMode hdr_mode;
    uint32_t width;
    uint32_t height;
    bool allow_software;
    bool vsync;
    bool want_alpha;
    bool debug;
    bool zero_copy;
} MpvWgpuConfig;

typedef struct MpvWgpuSurfaceDesc {
    MpvWgpuSurfaceKind kind;
    void *display;  /* wl_display*, Display*, HINSTANCE, or NULL */
    void *window;   /* wl_surface*, (void*)(uintptr_t)Window, HWND, CAMetalLayer*, ANativeWindow* */
} MpvWgpuSurfaceDesc;

typedef struct MpvWgpuZeroCopyDesc {
    MpvWgpuZeroCopyKind kind;
    uint32_t num_planes;
    int32_t fds[4];
    uint32_t offsets[4];
    uint32_t strides[4];
    uint64_t modifiers[4];
    uint32_t drm_format;
    void *native_handle; /* IOSurfaceRef or HANDLE */
} MpvWgpuZeroCopyDesc;

typedef struct MpvWgpuFrameDesc {
    MpvWgpuPixelFormat format;
    uint32_t width;
    uint32_t height;
    uint32_t num_planes;
    const uint8_t *planes[4];
    uint32_t strides[4];
    MpvWgpuColorSpace color;
    MpvWgpuZeroCopyDesc zero_copy;
} MpvWgpuFrameDesc;

typedef struct MpvWgpuOsdQuad {
    int32_t dst_x;
    int32_t dst_y;
    int32_t dst_w;
    int32_t dst_h;
    int32_t src_x;
    int32_t src_y;
    int32_t src_w;
    int32_t src_h;
    uint32_t color_rgba; /* ABGR / RGBA packed for libass (R=bits 24..31, G=16..23, B=8..15, A=0..7) */
} MpvWgpuOsdQuad;

typedef struct MpvWgpuOsdPart {
    MpvWgpuOsdFormat format;
    uint64_t change_id;
    const uint8_t *atlas_data;
    uint32_t atlas_w;
    uint32_t atlas_h;
    uint32_t atlas_stride;
    const MpvWgpuOsdQuad *quads;
    uint32_t num_quads;
} MpvWgpuOsdPart;

typedef struct MpvWgpuRenderParams {
    uint32_t target_w;
    uint32_t target_h;
    MpvWgpuRect src_rect;
    MpvWgpuRect dst_rect;
    int32_t rotate_deg; /* 0, 90, 180, 270 */
    bool vflip;
    float bg_rgba[4];
    MpvWgpuScaleAlgo scale_algo;
    MpvWgpuToneMap tone_map;
    bool deband;
    float deband_threshold;
    float deband_range;
    int32_t deband_iterations;
    float dither_depth; /* 0 = auto, 8, 10 */
    float target_peak_nits; /* 0 = auto */
    MpvWgpuEqualizer equalizer;
    bool has_frame;
    bool interpolation;
    float interp_factor; /* 0.0 = previous frame, 1.0 = current frame */
    bool hdr_compute_peak;
} MpvWgpuRenderParams;

typedef struct MpvWgpuPassTiming {
    uint64_t duration_ns;
    char name[64];
} MpvWgpuPassTiming;

typedef struct MpvWgpuPerfData {
    uint32_t count;
    MpvWgpuPassTiming passes[16];
} MpvWgpuPerfData;

typedef struct MpvWgpuContext MpvWgpuContext;

const char *mpv_wgpu_version(void);
const char *mpv_wgpu_last_error(void);

MpvWgpuContext *mpv_wgpu_create(const MpvWgpuConfig *cfg, const MpvWgpuSurfaceDesc *surf);
void mpv_wgpu_destroy(MpvWgpuContext *ctx);

bool mpv_wgpu_resize(MpvWgpuContext *ctx, uint32_t width, uint32_t height);
bool mpv_wgpu_set_vsync(MpvWgpuContext *ctx, bool vsync);
bool mpv_wgpu_set_user_shader(MpvWgpuContext *ctx, const char *wgsl_source);
bool mpv_wgpu_set_icc_lut_3d(MpvWgpuContext *ctx, const float *rgba_lut, uint32_t size);

bool mpv_wgpu_upload_frame(MpvWgpuContext *ctx, const MpvWgpuFrameDesc *frame);
bool mpv_wgpu_update_osd_part(MpvWgpuContext *ctx, uint32_t part_idx, const MpvWgpuOsdPart *part);
void mpv_wgpu_clear_osd(MpvWgpuContext *ctx);

bool mpv_wgpu_render(MpvWgpuContext *ctx, const MpvWgpuRenderParams *params);
bool mpv_wgpu_present(MpvWgpuContext *ctx);

bool mpv_wgpu_screenshot(MpvWgpuContext *ctx, const MpvWgpuRenderParams *params,
                         uint32_t width, uint32_t height, uint8_t *out_rgba, size_t out_size);
bool mpv_wgpu_screenshot_strided(MpvWgpuContext *ctx, const MpvWgpuRenderParams *params,
                                 uint32_t width, uint32_t height, uint8_t *out_rgba,
                                 size_t out_stride, size_t out_size);

void mpv_wgpu_get_perf(const MpvWgpuContext *ctx, MpvWgpuPerfData *out_perf);
bool mpv_wgpu_is_hdr_active(const MpvWgpuContext *ctx);
const char *mpv_wgpu_adapter_name(const MpvWgpuContext *ctx);
const char *mpv_wgpu_backend_name(const MpvWgpuContext *ctx);

typedef struct MpvWgpuPackPos {
    int32_t x;
    int32_t y;
} MpvWgpuPackPos;

int32_t mpv_wgpu_pack_rects(MpvWgpuPackPos *in_sizes, MpvWgpuPackPos *out_pos,
                            int32_t count, int32_t *io_w, int32_t *io_h,
                            int32_t w_max, int32_t h_max, int32_t padding,
                            int32_t *out_used_w, int32_t *out_used_h);

#ifdef __cplusplus
}
#endif

#endif /* MPV_WGPU_H_ */
