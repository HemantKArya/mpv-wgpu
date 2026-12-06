#pragma once

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define PL_COLOR_SDR_WHITE 203.0f
#define PL_COLOR_HDR_BLACK 0.005f

enum pl_color_system {
    PL_COLOR_SYSTEM_UNKNOWN = 0,
    PL_COLOR_SYSTEM_BT_601,
    PL_COLOR_SYSTEM_BT_709,
    PL_COLOR_SYSTEM_SMPTE_240M,
    PL_COLOR_SYSTEM_BT_2020_NC,
    PL_COLOR_SYSTEM_BT_2020_C,
    PL_COLOR_SYSTEM_BT_2100_PQ,
    PL_COLOR_SYSTEM_BT_2100_HLG,
    PL_COLOR_SYSTEM_DOLBYVISION,
    PL_COLOR_SYSTEM_YCGCO,
    PL_COLOR_SYSTEM_YCGCO_RE,
    PL_COLOR_SYSTEM_YCGCO_RO,
    PL_COLOR_SYSTEM_RGB,
    PL_COLOR_SYSTEM_XYZ,
    PL_COLOR_SYSTEM_COUNT,
};

enum pl_color_levels {
    PL_COLOR_LEVELS_UNKNOWN = 0,
    PL_COLOR_LEVELS_LIMITED,
    PL_COLOR_LEVELS_FULL,
    PL_COLOR_LEVELS_COUNT,
};

enum pl_color_primaries {
    PL_COLOR_PRIM_UNKNOWN = 0,
    PL_COLOR_PRIM_BT_601_525,
    PL_COLOR_PRIM_BT_601_625,
    PL_COLOR_PRIM_BT_709,
    PL_COLOR_PRIM_BT_470M,
    PL_COLOR_PRIM_EBU_3213,
    PL_COLOR_PRIM_BT_2020,
    PL_COLOR_PRIM_APPLE,
    PL_COLOR_PRIM_ADOBE,
    PL_COLOR_PRIM_PRO_PHOTO,
    PL_COLOR_PRIM_CIE_1931,
    PL_COLOR_PRIM_DCI_P3,
    PL_COLOR_PRIM_DISPLAY_P3,
    PL_COLOR_PRIM_V_GAMUT,
    PL_COLOR_PRIM_S_GAMUT,
    PL_COLOR_PRIM_FILM_C,
    PL_COLOR_PRIM_ACES_AP0,
    PL_COLOR_PRIM_ACES_AP1,
    PL_COLOR_PRIM_COUNT,
};

enum pl_color_transfer {
    PL_COLOR_TRC_UNKNOWN = 0,
    PL_COLOR_TRC_BT_1886,
    PL_COLOR_TRC_SRGB,
    PL_COLOR_TRC_LINEAR,
    PL_COLOR_TRC_GAMMA18,
    PL_COLOR_TRC_GAMMA20,
    PL_COLOR_TRC_GAMMA22,
    PL_COLOR_TRC_GAMMA24,
    PL_COLOR_TRC_GAMMA26,
    PL_COLOR_TRC_GAMMA28,
    PL_COLOR_TRC_PRO_PHOTO,
    PL_COLOR_TRC_ST428,
    PL_COLOR_TRC_PQ,
    PL_COLOR_TRC_HLG,
    PL_COLOR_TRC_V_LOG,
    PL_COLOR_TRC_S_LOG1,
    PL_COLOR_TRC_S_LOG2,
    PL_COLOR_TRC_SCRGB,
    PL_COLOR_TRC_COUNT,
};

enum pl_chroma_location {
    PL_CHROMA_UNKNOWN = 0,
    PL_CHROMA_LEFT,
    PL_CHROMA_CENTER,
    PL_CHROMA_TOP_LEFT,
    PL_CHROMA_TOP_CENTER,
    PL_CHROMA_BOTTOM_LEFT,
    PL_CHROMA_BOTTOM_CENTER,
    PL_CHROMA_COUNT,
};

enum pl_alpha_mode {
    PL_ALPHA_UNKNOWN = 0,
    PL_ALPHA_INDEPENDENT,
    PL_ALPHA_PREMULTIPLIED,
    PL_ALPHA_NONE,
    PL_ALPHA_MODE_COUNT,
};

struct pl_bit_encoding {
    int sample_depth;
    int color_depth;
    int bit_shift;
};

struct pl_cie_xy {
    float x;
    float y;
};

struct pl_raw_primaries {
    struct pl_cie_xy red;
    struct pl_cie_xy green;
    struct pl_cie_xy blue;
    struct pl_cie_xy white;
};

typedef struct pl_matrix3x3 {
    float m[3][3];
} pl_matrix3x3;

struct pl_transform3x3 {
    struct pl_matrix3x3 mat;
    float c[3];
};

struct pl_hdr_bezier {
    float target_luma;
    float knee_x, knee_y;
    float anchors[15];
    int num_anchors;
};

enum pl_hdr_metadata_type {
    PL_HDR_METADATA_NONE = 0,
    PL_HDR_METADATA_HDR10 = 1 << 0,
    PL_HDR_METADATA_HDR10PLUS = 1 << 1,
    PL_HDR_METADATA_CIE_Y = 1 << 2,
};

struct pl_hdr_metadata {
    struct pl_raw_primaries prim;
    float min_luma;
    float max_luma;
    float max_cll;
    float max_fall;
    float scene_max[3];
    float scene_avg;
    struct pl_hdr_bezier ootf;
    float max_pq_y;
    float avg_pq_y;
};

struct pl_dovi_metadata {
    float nonlinear_offset[3];
    struct pl_matrix3x3 nonlinear;
    struct pl_matrix3x3 linear;
    struct {
        float offset;
        float coeffs[8];
        float pivots[7];
        int num_pivots;
    } comp[3];
};

struct pl_color_repr {
    enum pl_color_system sys;
    enum pl_color_levels levels;
    enum pl_alpha_mode alpha;
    struct pl_bit_encoding bits;
    const struct pl_dovi_metadata *dovi;
};

struct pl_color_space {
    enum pl_color_primaries primaries;
    enum pl_color_transfer transfer;
    struct pl_hdr_metadata hdr;
};

/* Namespace compat symbols so they never collide with a system libplacebo.so linked by FFmpeg */
#define pl_hdr_metadata_empty     mpv_compat_pl_hdr_metadata_empty
#define pl_bit_encoding_equal     mpv_compat_pl_bit_encoding_equal
#define pl_color_repr_equal       mpv_compat_pl_color_repr_equal
#define pl_color_space_equal      mpv_compat_pl_color_space_equal
#define pl_color_space_infer      mpv_compat_pl_color_space_infer
#define pl_color_space_merge      mpv_compat_pl_color_space_merge
#define pl_color_repr_merge       mpv_compat_pl_color_repr_merge
#define pl_transform3x3_invert    mpv_compat_pl_transform3x3_invert
#define pl_color_transfer_is_hdr  mpv_compat_pl_color_transfer_is_hdr
#define pl_color_space_is_hdr     mpv_compat_pl_color_space_is_hdr
#define pl_hdr_metadata_contains  mpv_compat_pl_hdr_metadata_contains
#define pl_raw_primaries_get      mpv_compat_pl_raw_primaries_get
#define pl_primaries_valid        mpv_compat_pl_primaries_valid
#define pl_raw_primaries_similar  mpv_compat_pl_raw_primaries_similar
#define pl_primaries_superset     mpv_compat_pl_primaries_superset
#define pl_get_xyz2rgb_matrix     mpv_compat_pl_get_xyz2rgb_matrix
#define pl_color_repr_decode      mpv_compat_pl_color_repr_decode

extern const struct pl_hdr_metadata pl_hdr_metadata_empty;

#define pl_color_repr_sdtv \
    ((struct pl_color_repr){ \
        .sys = PL_COLOR_SYSTEM_BT_601, \
        .levels = PL_COLOR_LEVELS_LIMITED, \
    })

#define pl_color_space_srgb \
    ((struct pl_color_space){ \
        .primaries = PL_COLOR_PRIM_BT_709, \
        .transfer = PL_COLOR_TRC_SRGB, \
    })

bool pl_bit_encoding_equal(const struct pl_bit_encoding *a, const struct pl_bit_encoding *b);
bool pl_color_repr_equal(const struct pl_color_repr *a, const struct pl_color_repr *b);
bool pl_color_space_equal(const struct pl_color_space *a, const struct pl_color_space *b);
void pl_color_space_infer(struct pl_color_space *csp);
void pl_color_space_merge(struct pl_color_space *orig, const struct pl_color_space *update);
void pl_color_repr_merge(struct pl_color_repr *orig, const struct pl_color_repr *update);
void pl_transform3x3_invert(struct pl_transform3x3 *t);
bool pl_color_transfer_is_hdr(enum pl_color_transfer trc);
bool pl_color_space_is_hdr(const struct pl_color_space *csp);
bool pl_hdr_metadata_contains(const struct pl_hdr_metadata *data, enum pl_hdr_metadata_type type);

const struct pl_raw_primaries *pl_raw_primaries_get(enum pl_color_primaries prim);
bool pl_primaries_valid(const struct pl_raw_primaries *prim);
bool pl_raw_primaries_similar(const struct pl_raw_primaries *a, const struct pl_raw_primaries *b);
bool pl_primaries_superset(const struct pl_raw_primaries *a, const struct pl_raw_primaries *b);
struct pl_matrix3x3 pl_get_xyz2rgb_matrix(const struct pl_raw_primaries *prim);
struct pl_matrix3x3 pl_color_repr_decode(struct pl_color_repr *repr, void *params);

#ifdef __cplusplus
}
#endif
