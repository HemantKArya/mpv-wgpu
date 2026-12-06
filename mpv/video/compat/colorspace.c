#include <math.h>
#include <string.h>

#include <libplacebo/colorspace.h>
#include <libplacebo/utils/libav.h>
#include <libswscale/swscale.h>

const struct pl_hdr_metadata pl_hdr_metadata_empty = {0};

bool pl_bit_encoding_equal(const struct pl_bit_encoding *a, const struct pl_bit_encoding *b)
{
    return a->sample_depth == b->sample_depth &&
           a->color_depth == b->color_depth &&
           a->bit_shift == b->bit_shift;
}

bool pl_color_repr_equal(const struct pl_color_repr *a, const struct pl_color_repr *b)
{
    return a->sys == b->sys &&
           a->levels == b->levels &&
           a->alpha == b->alpha &&
           pl_bit_encoding_equal(&a->bits, &b->bits) &&
           a->dovi == b->dovi;
}

static bool primaries_eq(const struct pl_raw_primaries *a, const struct pl_raw_primaries *b)
{
    return memcmp(a, b, sizeof(*a)) == 0;
}

bool pl_color_space_equal(const struct pl_color_space *a, const struct pl_color_space *b)
{
    return a->primaries == b->primaries &&
           a->transfer == b->transfer &&
           primaries_eq(&a->hdr.prim, &b->hdr.prim) &&
           a->hdr.min_luma == b->hdr.min_luma &&
           a->hdr.max_luma == b->hdr.max_luma &&
           a->hdr.max_cll == b->hdr.max_cll &&
           a->hdr.max_fall == b->hdr.max_fall &&
           a->hdr.scene_avg == b->hdr.scene_avg &&
           a->hdr.max_pq_y == b->hdr.max_pq_y &&
           a->hdr.avg_pq_y == b->hdr.avg_pq_y;
}

void pl_color_space_merge(struct pl_color_space *orig, const struct pl_color_space *update)
{
    if (!orig || !update)
        return;
    if (!orig->primaries)
        orig->primaries = update->primaries;
    if (!orig->transfer)
        orig->transfer = update->transfer;
    if (!pl_primaries_valid(&orig->hdr.prim) && pl_primaries_valid(&update->hdr.prim))
        orig->hdr.prim = update->hdr.prim;
    if (!orig->hdr.min_luma)
        orig->hdr.min_luma = update->hdr.min_luma;
    if (!orig->hdr.max_luma)
        orig->hdr.max_luma = update->hdr.max_luma;
    if (!orig->hdr.max_cll)
        orig->hdr.max_cll = update->hdr.max_cll;
    if (!orig->hdr.max_fall)
        orig->hdr.max_fall = update->hdr.max_fall;
    for (int i = 0; i < 3; i++) {
        if (!orig->hdr.scene_max[i])
            orig->hdr.scene_max[i] = update->hdr.scene_max[i];
    }
    if (!orig->hdr.scene_avg)
        orig->hdr.scene_avg = update->hdr.scene_avg;
    if (!orig->hdr.max_pq_y)
        orig->hdr.max_pq_y = update->hdr.max_pq_y;
    if (!orig->hdr.avg_pq_y)
        orig->hdr.avg_pq_y = update->hdr.avg_pq_y;
    if (!orig->hdr.ootf.num_anchors && update->hdr.ootf.num_anchors)
        orig->hdr.ootf = update->hdr.ootf;
}

void pl_color_repr_merge(struct pl_color_repr *orig, const struct pl_color_repr *update)
{
    if (!orig || !update)
        return;
    if (!orig->sys)
        orig->sys = update->sys;
    if (!orig->levels)
        orig->levels = update->levels;
    if (!orig->alpha)
        orig->alpha = update->alpha;
    if (!orig->bits.sample_depth)
        orig->bits.sample_depth = update->bits.sample_depth;
    if (!orig->bits.color_depth)
        orig->bits.color_depth = update->bits.color_depth;
    if (!orig->bits.bit_shift)
        orig->bits.bit_shift = update->bits.bit_shift;
    if (!orig->dovi)
        orig->dovi = update->dovi;
}

void pl_transform3x3_invert(struct pl_transform3x3 *t)
{
    if (!t)
        return;
    const float (*m)[3] = t->mat.m;
    double a00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
    double a01 = m[0][2] * m[2][1] - m[0][1] * m[2][2];
    double a02 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
    double a10 = m[1][2] * m[2][0] - m[1][0] * m[2][2];
    double a11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
    double a12 = m[0][2] * m[1][0] - m[0][0] * m[1][2];
    double a20 = m[1][0] * m[2][1] - m[1][1] * m[2][0];
    double a21 = m[0][1] * m[2][0] - m[0][0] * m[2][1];
    double a22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];
    double det = m[0][0] * a00 + m[0][1] * a10 + m[0][2] * a20;
    if (fabs(det) < 1e-12)
        return;
    double inv_det = 1.0 / det;
    struct pl_matrix3x3 inv = {{
        {(float)(a00 * inv_det), (float)(a01 * inv_det), (float)(a02 * inv_det)},
        {(float)(a10 * inv_det), (float)(a11 * inv_det), (float)(a12 * inv_det)},
        {(float)(a20 * inv_det), (float)(a21 * inv_det), (float)(a22 * inv_det)},
    }};
    float c[3];
    for (int i = 0; i < 3; i++) {
        c[i] = -(inv.m[i][0] * t->c[0] +
                 inv.m[i][1] * t->c[1] +
                 inv.m[i][2] * t->c[2]);
    }
    t->mat = inv;
    memcpy(t->c, c, sizeof(c));
}

bool pl_color_transfer_is_hdr(enum pl_color_transfer trc)
{
    return trc == PL_COLOR_TRC_PQ ||
           trc == PL_COLOR_TRC_HLG ||
           trc == PL_COLOR_TRC_V_LOG ||
           trc == PL_COLOR_TRC_S_LOG1 ||
           trc == PL_COLOR_TRC_S_LOG2 ||
           trc == PL_COLOR_TRC_SCRGB;
}

bool pl_color_space_is_hdr(const struct pl_color_space *csp)
{
    return pl_color_transfer_is_hdr(csp->transfer) ||
           csp->hdr.max_luma > PL_COLOR_SDR_WHITE;
}

void pl_color_space_infer(struct pl_color_space *csp)
{
    if (csp->primaries == PL_COLOR_PRIM_UNKNOWN)
        csp->primaries = PL_COLOR_PRIM_BT_709;
    if (csp->transfer == PL_COLOR_TRC_UNKNOWN)
        csp->transfer = PL_COLOR_TRC_BT_1886;
    if (!csp->hdr.max_luma) {
        if (csp->transfer == PL_COLOR_TRC_PQ)
            csp->hdr.max_luma = 10000.0f;
        else if (csp->transfer == PL_COLOR_TRC_HLG)
            csp->hdr.max_luma = 1000.0f;
        else
            csp->hdr.max_luma = PL_COLOR_SDR_WHITE;
    }
    if (!csp->hdr.min_luma && pl_color_transfer_is_hdr(csp->transfer))
        csp->hdr.min_luma = PL_COLOR_HDR_BLACK;
}

bool pl_hdr_metadata_contains(const struct pl_hdr_metadata *data, enum pl_hdr_metadata_type type)
{
    if (!data)
        return false;
    switch (type) {
    case PL_HDR_METADATA_HDR10:
        return pl_primaries_valid(&data->prim) || data->max_luma > 0 ||
               data->min_luma > 0 || data->max_cll > 0 || data->max_fall > 0;
    case PL_HDR_METADATA_HDR10PLUS:
        return data->scene_max[0] > 0 || data->scene_max[1] > 0 ||
               data->scene_max[2] > 0 || data->scene_avg > 0 ||
               data->ootf.num_anchors > 0;
    case PL_HDR_METADATA_CIE_Y:
        return data->max_pq_y > 0 || data->avg_pq_y > 0;
    default:
        return false;
    }
}

const struct pl_raw_primaries *pl_raw_primaries_get(enum pl_color_primaries prim)
{
    static const struct pl_raw_primaries bt709 = {
        {0.640f, 0.330f}, {0.300f, 0.600f}, {0.150f, 0.060f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries bt601_525 = {
        {0.630f, 0.340f}, {0.310f, 0.595f}, {0.155f, 0.070f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries bt601_625 = {
        {0.640f, 0.330f}, {0.290f, 0.600f}, {0.150f, 0.060f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries bt470m = {
        {0.670f, 0.330f}, {0.210f, 0.710f}, {0.140f, 0.080f}, {0.3100f, 0.3160f}
    };
    static const struct pl_raw_primaries ebu3213 = {
        {0.630f, 0.340f}, {0.295f, 0.605f}, {0.155f, 0.077f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries bt2020 = {
        {0.708f, 0.292f}, {0.170f, 0.797f}, {0.131f, 0.046f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries dci_p3 = {
        {0.680f, 0.320f}, {0.265f, 0.690f}, {0.150f, 0.060f}, {0.3140f, 0.3510f}
    };
    static const struct pl_raw_primaries display_p3 = {
        {0.680f, 0.320f}, {0.265f, 0.690f}, {0.150f, 0.060f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries adobe = {
        {0.640f, 0.330f}, {0.210f, 0.710f}, {0.150f, 0.060f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries apple = {
        {0.625f, 0.340f}, {0.280f, 0.595f}, {0.155f, 0.070f}, {0.3127f, 0.3290f}
    };
    static const struct pl_raw_primaries prophoto = {
        {0.7347f, 0.2653f}, {0.1596f, 0.8404f}, {0.0366f, 0.0001f}, {0.3457f, 0.3585f}
    };
    static const struct pl_raw_primaries cie1931 = {
        {0.7347f, 0.2653f}, {0.2738f, 0.7174f}, {0.1666f, 0.0089f}, {1.0f/3.0f, 1.0f/3.0f}
    };
    static const struct pl_raw_primaries aces_ap0 = {
        {0.7347f, 0.2653f}, {0.0000f, 1.0000f}, {0.0001f, -0.0770f}, {0.32168f, 0.33767f}
    };
    static const struct pl_raw_primaries aces_ap1 = {
        {0.7130f, 0.2930f}, {0.1650f, 0.8300f}, {0.1280f, 0.0440f}, {0.32168f, 0.33767f}
    };

    switch (prim) {
    case PL_COLOR_PRIM_BT_601_525: return &bt601_525;
    case PL_COLOR_PRIM_BT_601_625: return &bt601_625;
    case PL_COLOR_PRIM_BT_470M:    return &bt470m;
    case PL_COLOR_PRIM_EBU_3213:   return &ebu3213;
    case PL_COLOR_PRIM_BT_2020:    return &bt2020;
    case PL_COLOR_PRIM_DCI_P3:     return &dci_p3;
    case PL_COLOR_PRIM_DISPLAY_P3: return &display_p3;
    case PL_COLOR_PRIM_ADOBE:      return &adobe;
    case PL_COLOR_PRIM_APPLE:      return &apple;
    case PL_COLOR_PRIM_PRO_PHOTO:  return &prophoto;
    case PL_COLOR_PRIM_CIE_1931:   return &cie1931;
    case PL_COLOR_PRIM_ACES_AP0:   return &aces_ap0;
    case PL_COLOR_PRIM_ACES_AP1:   return &aces_ap1;
    default:                       return &bt709;
    }
}

static bool cie_valid(struct pl_cie_xy c)
{
    return c.x > 0.0f && c.y > 0.0f && c.x < 1.0f && c.y < 1.0f;
}

bool pl_primaries_valid(const struct pl_raw_primaries *prim)
{
    return prim && cie_valid(prim->red) && cie_valid(prim->green) &&
           cie_valid(prim->blue) && cie_valid(prim->white);
}

bool pl_raw_primaries_similar(const struct pl_raw_primaries *a, const struct pl_raw_primaries *b)
{
    if (!a || !b)
        return false;
    return fabsf(a->red.x - b->red.x) < 0.005f &&
           fabsf(a->red.y - b->red.y) < 0.005f &&
           fabsf(a->green.x - b->green.x) < 0.005f &&
           fabsf(a->green.y - b->green.y) < 0.005f &&
           fabsf(a->blue.x - b->blue.x) < 0.005f &&
           fabsf(a->blue.y - b->blue.y) < 0.005f &&
           fabsf(a->white.x - b->white.x) < 0.005f &&
           fabsf(a->white.y - b->white.y) < 0.005f;
}

static float cross2(struct pl_cie_xy a, struct pl_cie_xy b, struct pl_cie_xy c)
{
    return (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
}

static bool point_in_triangle(struct pl_cie_xy p, const struct pl_raw_primaries *tri)
{
    float d1 = cross2(tri->red, tri->green, p);
    float d2 = cross2(tri->green, tri->blue, p);
    float d3 = cross2(tri->blue, tri->red, p);
    bool has_neg = (d1 < -1e-5f) || (d2 < -1e-5f) || (d3 < -1e-5f);
    bool has_pos = (d1 >  1e-5f) || (d2 >  1e-5f) || (d3 >  1e-5f);
    return !(has_neg && has_pos);
}

bool pl_primaries_superset(const struct pl_raw_primaries *a, const struct pl_raw_primaries *b)
{
    if (!pl_primaries_valid(a) || !pl_primaries_valid(b))
        return false;
    return point_in_triangle(b->red, a) &&
           point_in_triangle(b->green, a) &&
           point_in_triangle(b->blue, a);
}

static struct pl_matrix3x3 invert3x3(struct pl_matrix3x3 m)
{
    float a = m.m[1][1] * m.m[2][2] - m.m[1][2] * m.m[2][1];
    float b = -(m.m[1][0] * m.m[2][2] - m.m[1][2] * m.m[2][0]);
    float c = m.m[1][0] * m.m[2][1] - m.m[1][1] * m.m[2][0];
    float d = -(m.m[0][1] * m.m[2][2] - m.m[0][2] * m.m[2][1]);
    float e = m.m[0][0] * m.m[2][2] - m.m[0][2] * m.m[2][0];
    float f = -(m.m[0][0] * m.m[2][1] - m.m[0][1] * m.m[2][0]);
    float g = m.m[0][1] * m.m[1][2] - m.m[0][2] * m.m[1][1];
    float h = -(m.m[0][0] * m.m[1][2] - m.m[0][2] * m.m[1][0]);
    float i = m.m[0][0] * m.m[1][1] - m.m[0][1] * m.m[1][0];
    float det = m.m[0][0] * a + m.m[0][1] * b + m.m[0][2] * c;
    if (fabsf(det) < 1e-12f)
        return (struct pl_matrix3x3){{{1, 0, 0}, {0, 1, 0}, {0, 0, 1}}};
    float inv = 1.0f / det;
    return (struct pl_matrix3x3){{
        {a * inv, d * inv, g * inv},
        {b * inv, e * inv, h * inv},
        {c * inv, f * inv, i * inv},
    }};
}

struct pl_matrix3x3 pl_get_xyz2rgb_matrix(const struct pl_raw_primaries *prim)
{
    if (!pl_primaries_valid(prim))
        prim = pl_raw_primaries_get(PL_COLOR_PRIM_BT_709);

    struct pl_matrix3x3 m = {{
        {prim->red.x / prim->red.y, prim->green.x / prim->green.y, prim->blue.x / prim->blue.y},
        {1.0f, 1.0f, 1.0f},
        {(1.0f - prim->red.x - prim->red.y) / prim->red.y,
         (1.0f - prim->green.x - prim->green.y) / prim->green.y,
         (1.0f - prim->blue.x - prim->blue.y) / prim->blue.y},
    }};
    struct pl_matrix3x3 inv = invert3x3(m);
    float wx = prim->white.x / prim->white.y;
    float wy = 1.0f;
    float wz = (1.0f - prim->white.x - prim->white.y) / prim->white.y;
    float sr = inv.m[0][0] * wx + inv.m[0][1] * wy + inv.m[0][2] * wz;
    float sg = inv.m[1][0] * wx + inv.m[1][1] * wy + inv.m[1][2] * wz;
    float sb = inv.m[2][0] * wx + inv.m[2][1] * wy + inv.m[2][2] * wz;
    struct pl_matrix3x3 rgb2xyz = {{
        {m.m[0][0] * sr, m.m[0][1] * sg, m.m[0][2] * sb},
        {m.m[1][0] * sr, m.m[1][1] * sg, m.m[1][2] * sb},
        {m.m[2][0] * sr, m.m[2][1] * sg, m.m[2][2] * sb},
    }};
    return invert3x3(rgb2xyz);
}

struct pl_matrix3x3 pl_color_repr_decode(struct pl_color_repr *repr, void *params)
{
    (void)repr;
    (void)params;
    return (struct pl_matrix3x3){{{1, 0, 0}, {0, 1, 0}, {0, 0, 1}}};
}

enum pl_color_system pl_system_from_av(enum AVColorSpace spc)
{
    switch (spc) {
    case AVCOL_SPC_RGB:                 return PL_COLOR_SYSTEM_RGB;
    case AVCOL_SPC_BT709:               return PL_COLOR_SYSTEM_BT_709;
    case AVCOL_SPC_FCC:
    case AVCOL_SPC_BT470BG:
    case AVCOL_SPC_SMPTE170M:           return PL_COLOR_SYSTEM_BT_601;
    case AVCOL_SPC_SMPTE240M:           return PL_COLOR_SYSTEM_SMPTE_240M;
    case AVCOL_SPC_YCGCO:               return PL_COLOR_SYSTEM_YCGCO;
    case AVCOL_SPC_BT2020_NCL:          return PL_COLOR_SYSTEM_BT_2020_NC;
    case AVCOL_SPC_BT2020_CL:           return PL_COLOR_SYSTEM_BT_2020_C;
    case AVCOL_SPC_SMPTE2085:           return PL_COLOR_SYSTEM_XYZ;
    case AVCOL_SPC_ICTCP:               return PL_COLOR_SYSTEM_BT_2100_PQ;
    default:                            return PL_COLOR_SYSTEM_UNKNOWN;
    }
}

enum AVColorSpace pl_system_to_av(enum pl_color_system sys)
{
    switch (sys) {
    case PL_COLOR_SYSTEM_RGB:           return AVCOL_SPC_RGB;
    case PL_COLOR_SYSTEM_BT_709:        return AVCOL_SPC_BT709;
    case PL_COLOR_SYSTEM_BT_601:        return AVCOL_SPC_SMPTE170M;
    case PL_COLOR_SYSTEM_SMPTE_240M:    return AVCOL_SPC_SMPTE240M;
    case PL_COLOR_SYSTEM_YCGCO:         return AVCOL_SPC_YCGCO;
    case PL_COLOR_SYSTEM_BT_2020_NC:    return AVCOL_SPC_BT2020_NCL;
    case PL_COLOR_SYSTEM_BT_2020_C:     return AVCOL_SPC_BT2020_CL;
    case PL_COLOR_SYSTEM_XYZ:           return AVCOL_SPC_SMPTE2085;
    case PL_COLOR_SYSTEM_BT_2100_PQ:
    case PL_COLOR_SYSTEM_BT_2100_HLG:   return AVCOL_SPC_ICTCP;
    default:                            return AVCOL_SPC_UNSPECIFIED;
    }
}

enum pl_color_levels pl_levels_from_av(enum AVColorRange range)
{
    switch (range) {
    case AVCOL_RANGE_MPEG:  return PL_COLOR_LEVELS_LIMITED;
    case AVCOL_RANGE_JPEG:  return PL_COLOR_LEVELS_FULL;
    default:                return PL_COLOR_LEVELS_UNKNOWN;
    }
}

enum AVColorRange pl_levels_to_av(enum pl_color_levels levels)
{
    switch (levels) {
    case PL_COLOR_LEVELS_LIMITED:   return AVCOL_RANGE_MPEG;
    case PL_COLOR_LEVELS_FULL:      return AVCOL_RANGE_JPEG;
    default:                        return AVCOL_RANGE_UNSPECIFIED;
    }
}

enum pl_color_primaries pl_primaries_from_av(enum AVColorPrimaries prim)
{
    switch (prim) {
    case AVCOL_PRI_BT709:       return PL_COLOR_PRIM_BT_709;
    case AVCOL_PRI_BT470M:      return PL_COLOR_PRIM_BT_470M;
    case AVCOL_PRI_BT470BG:     return PL_COLOR_PRIM_BT_601_625;
    case AVCOL_PRI_SMPTE170M:
    case AVCOL_PRI_SMPTE240M:   return PL_COLOR_PRIM_BT_601_525;
    case AVCOL_PRI_FILM:        return PL_COLOR_PRIM_FILM_C;
    case AVCOL_PRI_BT2020:      return PL_COLOR_PRIM_BT_2020;
    case AVCOL_PRI_SMPTE428:    return PL_COLOR_PRIM_CIE_1931;
    case AVCOL_PRI_SMPTE431:    return PL_COLOR_PRIM_DCI_P3;
    case AVCOL_PRI_SMPTE432:    return PL_COLOR_PRIM_DISPLAY_P3;
    case AVCOL_PRI_JEDEC_P22:   return PL_COLOR_PRIM_EBU_3213;
    default:                    return PL_COLOR_PRIM_UNKNOWN;
    }
}

enum AVColorPrimaries pl_primaries_to_av(enum pl_color_primaries prim)
{
    switch (prim) {
    case PL_COLOR_PRIM_BT_709:      return AVCOL_PRI_BT709;
    case PL_COLOR_PRIM_BT_470M:     return AVCOL_PRI_BT470M;
    case PL_COLOR_PRIM_BT_601_625:  return AVCOL_PRI_BT470BG;
    case PL_COLOR_PRIM_BT_601_525:  return AVCOL_PRI_SMPTE170M;
    case PL_COLOR_PRIM_FILM_C:      return AVCOL_PRI_FILM;
    case PL_COLOR_PRIM_BT_2020:     return AVCOL_PRI_BT2020;
    case PL_COLOR_PRIM_CIE_1931:    return AVCOL_PRI_SMPTE428;
    case PL_COLOR_PRIM_DCI_P3:      return AVCOL_PRI_SMPTE431;
    case PL_COLOR_PRIM_DISPLAY_P3:  return AVCOL_PRI_SMPTE432;
    case PL_COLOR_PRIM_EBU_3213:    return AVCOL_PRI_JEDEC_P22;
    default:                        return AVCOL_PRI_UNSPECIFIED;
    }
}

enum pl_color_transfer pl_transfer_from_av(enum AVColorTransferCharacteristic trc)
{
    switch (trc) {
    case AVCOL_TRC_BT709:
    case AVCOL_TRC_SMPTE170M:
    case AVCOL_TRC_BT2020_10:
    case AVCOL_TRC_BT2020_12:   return PL_COLOR_TRC_BT_1886;
    case AVCOL_TRC_GAMMA22:     return PL_COLOR_TRC_GAMMA22;
    case AVCOL_TRC_GAMMA28:     return PL_COLOR_TRC_GAMMA28;
    case AVCOL_TRC_LINEAR:      return PL_COLOR_TRC_LINEAR;
    case AVCOL_TRC_IEC61966_2_1:return PL_COLOR_TRC_SRGB;
    case AVCOL_TRC_SMPTEST2084: return PL_COLOR_TRC_PQ;
    case AVCOL_TRC_ARIB_STD_B67:return PL_COLOR_TRC_HLG;
    case AVCOL_TRC_SMPTE428:    return PL_COLOR_TRC_ST428;
    default:                    return PL_COLOR_TRC_UNKNOWN;
    }
}

enum AVColorTransferCharacteristic pl_transfer_to_av(enum pl_color_transfer trc)
{
    switch (trc) {
    case PL_COLOR_TRC_BT_1886:  return AVCOL_TRC_BT709;
    case PL_COLOR_TRC_GAMMA22:  return AVCOL_TRC_GAMMA22;
    case PL_COLOR_TRC_GAMMA28:  return AVCOL_TRC_GAMMA28;
    case PL_COLOR_TRC_LINEAR:   return AVCOL_TRC_LINEAR;
    case PL_COLOR_TRC_SRGB:     return AVCOL_TRC_IEC61966_2_1;
    case PL_COLOR_TRC_PQ:       return AVCOL_TRC_SMPTEST2084;
    case PL_COLOR_TRC_HLG:      return AVCOL_TRC_ARIB_STD_B67;
    case PL_COLOR_TRC_ST428:    return AVCOL_TRC_SMPTE428;
    default:                    return AVCOL_TRC_UNSPECIFIED;
    }
}

enum pl_chroma_location pl_chroma_from_av(enum AVChromaLocation loc)
{
    switch (loc) {
    case AVCHROMA_LOC_LEFT:         return PL_CHROMA_LEFT;
    case AVCHROMA_LOC_CENTER:       return PL_CHROMA_CENTER;
    case AVCHROMA_LOC_TOPLEFT:      return PL_CHROMA_TOP_LEFT;
    case AVCHROMA_LOC_TOP:          return PL_CHROMA_TOP_CENTER;
    case AVCHROMA_LOC_BOTTOMLEFT:   return PL_CHROMA_BOTTOM_LEFT;
    case AVCHROMA_LOC_BOTTOM:       return PL_CHROMA_BOTTOM_CENTER;
    default:                        return PL_CHROMA_UNKNOWN;
    }
}

enum AVChromaLocation pl_chroma_to_av(enum pl_chroma_location loc)
{
    switch (loc) {
    case PL_CHROMA_LEFT:            return AVCHROMA_LOC_LEFT;
    case PL_CHROMA_CENTER:          return AVCHROMA_LOC_CENTER;
    case PL_CHROMA_TOP_LEFT:        return AVCHROMA_LOC_TOPLEFT;
    case PL_CHROMA_TOP_CENTER:      return AVCHROMA_LOC_TOP;
    case PL_CHROMA_BOTTOM_LEFT:     return AVCHROMA_LOC_BOTTOMLEFT;
    case PL_CHROMA_BOTTOM_CENTER:   return AVCHROMA_LOC_BOTTOM;
    default:                        return AVCHROMA_LOC_UNSPECIFIED;
    }
}

enum pl_alpha_mode pl_alpha_from_av(int alpha)
{
    switch (alpha) {
    case 1:  return PL_ALPHA_INDEPENDENT;
    case 2:  return PL_ALPHA_PREMULTIPLIED;
    default: return PL_ALPHA_NONE;
    }
}

int pl_alpha_to_av(enum pl_alpha_mode mode)
{
    switch (mode) {
    case PL_ALPHA_INDEPENDENT:   return 1;
    case PL_ALPHA_PREMULTIPLIED: return 2;
    default:                     return 0;
    }
}

void pl_avframe_set_color(AVFrame *frame, struct pl_color_space csp)
{
    frame->color_primaries = pl_primaries_to_av(csp.primaries);
    frame->color_trc = pl_transfer_to_av(csp.transfer);
}

void pl_avframe_set_repr(AVFrame *frame, struct pl_color_repr repr)
{
    frame->colorspace = pl_system_to_av(repr.sys);
    frame->color_range = pl_levels_to_av(repr.levels);
}

void pl_map_hdr_metadata(struct pl_hdr_metadata *out, const struct pl_av_hdr_metadata *data)
{
    if (!out || !data)
        return;

    if (data->mdm) {
        const AVMasteringDisplayMetadata *mdm = data->mdm;
        if (mdm->has_primaries) {
            out->prim.red.x   = av_q2d(mdm->display_primaries[0][0]);
            out->prim.red.y   = av_q2d(mdm->display_primaries[0][1]);
            out->prim.green.x = av_q2d(mdm->display_primaries[1][0]);
            out->prim.green.y = av_q2d(mdm->display_primaries[1][1]);
            out->prim.blue.x  = av_q2d(mdm->display_primaries[2][0]);
            out->prim.blue.y  = av_q2d(mdm->display_primaries[2][1]);
            out->prim.white.x = av_q2d(mdm->white_point[0]);
            out->prim.white.y = av_q2d(mdm->white_point[1]);
        }
        if (mdm->has_luminance) {
            out->max_luma = av_q2d(mdm->max_luminance);
            out->min_luma = av_q2d(mdm->min_luminance);
        }
    }

    if (data->clm) {
        out->max_cll = data->clm->MaxCLL;
        out->max_fall = data->clm->MaxFALL;
    }

    if (data->dhp && data->dhp->num_windows > 0) {
        const AVHDRPlusColorTransformParams *pars = &data->dhp->params[0];
        for (int i = 0; i < 3; i++)
            out->scene_max[i] = av_q2d(pars->maxscl[i]) * 10000.0f;
        out->scene_avg = av_q2d(pars->average_maxrgb) * 10000.0f;
        if (pars->tone_mapping_flag) {
            out->ootf.knee_x = av_q2d(pars->knee_point_x);
            out->ootf.knee_y = av_q2d(pars->knee_point_y);
            out->ootf.num_anchors = pars->num_bezier_curve_anchors;
            if (out->ootf.num_anchors > 15)
                out->ootf.num_anchors = 15;
            for (int i = 0; i < out->ootf.num_anchors; i++)
                out->ootf.anchors[i] = av_q2d(pars->bezier_curve_anchors[i]);
        }
    }
}

void pl_map_avdovi_metadata(struct pl_color_space *color, struct pl_color_repr *repr,
                            struct pl_dovi_metadata *dovi, const AVDOVIMetadata *metadata)
{
    if (!color || !repr || !dovi || !metadata)
        return;

    const AVDOVIRpuDataHeader *hdr = av_dovi_get_header(metadata);
    const AVDOVIColorMetadata *cm = av_dovi_get_color(metadata);
    if (!hdr || !cm)
        return;

    memset(dovi, 0, sizeof(*dovi));
    for (int i = 0; i < 3; i++) {
        dovi->nonlinear_offset[i] = av_q2d(cm->ycc_to_rgb_offset[i]);
        for (int j = 0; j < 3; j++) {
            dovi->nonlinear.m[i][j] = av_q2d(cm->ycc_to_rgb_matrix[i * 3 + j]);
            dovi->linear.m[i][j] = av_q2d(cm->rgb_to_lms_matrix[i * 3 + j]);
        }
    }

    repr->dovi = dovi;
    if (hdr->rpu_type == 2) {
        repr->sys = PL_COLOR_SYSTEM_DOLBYVISION;
        color->primaries = PL_COLOR_PRIM_BT_2020;
        color->transfer = PL_COLOR_TRC_PQ;
    }
}

void pl_hdr_metadata_from_dovi_rpu(struct pl_hdr_metadata *out, const uint8_t *buf, size_t size)
{
    (void)out;
    (void)buf;
    (void)size;
}
