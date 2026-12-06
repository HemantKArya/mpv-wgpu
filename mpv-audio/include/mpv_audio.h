#ifndef MPV_AUDIO_H
#define MPV_AUDIO_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MpvAudioRing MpvAudioRing;
typedef struct MpvAudioScratch MpvAudioScratch;
typedef struct MpvAudioWsola MpvAudioWsola;

typedef struct MpvAudioScaletempo2Opts {
    float min_playback_rate;
    float max_playback_rate;
    float ola_window_size_ms;
    float wsola_search_interval_ms;
} MpvAudioScaletempo2Opts;

/* Wait-free SPSC PCM ring buffer */
MpvAudioRing *mpv_audio_ring_create(size_t min_capacity_bytes);
size_t mpv_audio_ring_push(const MpvAudioRing *ring, const uint8_t *data, size_t len);
size_t mpv_audio_ring_pop(const MpvAudioRing *ring, uint8_t *out, size_t len);
size_t mpv_audio_ring_available_read(const MpvAudioRing *ring);
size_t mpv_audio_ring_available_write(const MpvAudioRing *ring);
void mpv_audio_ring_clear(const MpvAudioRing *ring);
void mpv_audio_ring_destroy(MpvAudioRing *ring);

/* Pre-allocated RT-safe conversion scratch buffer */
MpvAudioScratch *mpv_audio_scratch_create(size_t initial_bytes);
uint8_t *mpv_audio_scratch_ensure(MpvAudioScratch *scratch, size_t needed_bytes);
void mpv_audio_scratch_destroy(MpvAudioScratch *scratch);

/* SIMD WSOLA scaletempo2 engine */
MpvAudioWsola *mpv_audio_wsola_create(const MpvAudioScaletempo2Opts *opts);
void mpv_audio_wsola_destroy(MpvAudioWsola *ctx);
void mpv_audio_wsola_init(MpvAudioWsola *ctx, int32_t channels, int32_t sample_rate,
                          const MpvAudioScaletempo2Opts *opts);
void mpv_audio_wsola_reset(MpvAudioWsola *ctx);
int32_t mpv_audio_wsola_ola_hop_size(const MpvAudioWsola *ctx);
int32_t mpv_audio_wsola_channels(const MpvAudioWsola *ctx);
double mpv_audio_wsola_get_latency(const MpvAudioWsola *ctx, double playback_rate);
int32_t mpv_audio_wsola_fill_input(MpvAudioWsola *ctx, const uint8_t *const *planes,
                                   int32_t frame_size, double playback_rate);
void mpv_audio_wsola_set_final(MpvAudioWsola *ctx);
int32_t mpv_audio_wsola_fill_output(MpvAudioWsola *ctx, float *const *dest,
                                    int32_t dest_size, double playback_rate);
bool mpv_audio_wsola_frames_available(const MpvAudioWsola *ctx, double playback_rate);

#ifdef __cplusplus
}
#endif

#endif /* MPV_AUDIO_H */
