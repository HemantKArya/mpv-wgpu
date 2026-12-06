#pragma once

#include <libavutil/frame.h>
#include <libavutil/pixfmt.h>
#include <libavutil/mastering_display_metadata.h>
#include <libavutil/hdr_dynamic_metadata.h>
#include <libavutil/dovi_meta.h>

#include <libplacebo/colorspace.h>

#ifdef __cplusplus
extern "C" {
#endif

struct pl_av_hdr_metadata {
    const AVMasteringDisplayMetadata *mdm;
    const AVContentLightMetadata *clm;
    const AVDynamicHDRPlus *dhp;
};

/* Namespace compat symbols so they never collide with a system libplacebo.so linked by FFmpeg */
#define pl_system_from_av              mpv_compat_pl_system_from_av
#define pl_system_to_av                mpv_compat_pl_system_to_av
#define pl_levels_from_av              mpv_compat_pl_levels_from_av
#define pl_levels_to_av                mpv_compat_pl_levels_to_av
#define pl_primaries_from_av           mpv_compat_pl_primaries_from_av
#define pl_primaries_to_av             mpv_compat_pl_primaries_to_av
#define pl_transfer_from_av            mpv_compat_pl_transfer_from_av
#define pl_transfer_to_av              mpv_compat_pl_transfer_to_av
#define pl_chroma_from_av              mpv_compat_pl_chroma_from_av
#define pl_chroma_to_av                mpv_compat_pl_chroma_to_av
#define pl_alpha_from_av               mpv_compat_pl_alpha_from_av
#define pl_alpha_to_av                 mpv_compat_pl_alpha_to_av
#define pl_avframe_set_color           mpv_compat_pl_avframe_set_color
#define pl_avframe_set_repr            mpv_compat_pl_avframe_set_repr
#define pl_map_hdr_metadata            mpv_compat_pl_map_hdr_metadata
#define pl_map_avdovi_metadata         mpv_compat_pl_map_avdovi_metadata
#define pl_hdr_metadata_from_dovi_rpu  mpv_compat_pl_hdr_metadata_from_dovi_rpu

enum pl_color_system pl_system_from_av(enum AVColorSpace spc);
enum AVColorSpace pl_system_to_av(enum pl_color_system sys);
enum pl_color_levels pl_levels_from_av(enum AVColorRange range);
enum AVColorRange pl_levels_to_av(enum pl_color_levels levels);
enum pl_color_primaries pl_primaries_from_av(enum AVColorPrimaries prim);
enum AVColorPrimaries pl_primaries_to_av(enum pl_color_primaries prim);
enum pl_color_transfer pl_transfer_from_av(enum AVColorTransferCharacteristic trc);
enum AVColorTransferCharacteristic pl_transfer_to_av(enum pl_color_transfer trc);
enum pl_chroma_location pl_chroma_from_av(enum AVChromaLocation loc);
enum AVChromaLocation pl_chroma_to_av(enum pl_chroma_location loc);
enum pl_alpha_mode pl_alpha_from_av(int alpha);
int pl_alpha_to_av(enum pl_alpha_mode mode);

void pl_avframe_set_color(AVFrame *frame, struct pl_color_space csp);
void pl_avframe_set_repr(AVFrame *frame, struct pl_color_repr repr);

void pl_map_hdr_metadata(struct pl_hdr_metadata *out, const struct pl_av_hdr_metadata *data);
void pl_map_avdovi_metadata(struct pl_color_space *color, struct pl_color_repr *repr,
                            struct pl_dovi_metadata *dovi, const AVDOVIMetadata *metadata);
void pl_hdr_metadata_from_dovi_rpu(struct pl_hdr_metadata *out, const uint8_t *buf, size_t size);

#ifdef __cplusplus
}
#endif
