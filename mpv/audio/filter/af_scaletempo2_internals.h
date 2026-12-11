#ifndef MPV_AF_SCALETEMPO2_INTERNALS_H
#define MPV_AF_SCALETEMPO2_INTERNALS_H

#include <stdbool.h>
#include <stdint.h>
#include "mpvx.h"

struct mp_scaletempo2_opts {
    float min_playback_rate;
    float max_playback_rate;
    float ola_window_size_ms;
    float wsola_search_interval_ms;
};

struct mp_scaletempo2 {
    struct mp_scaletempo2_opts *opts;
    int channels;
    int samples_per_second;
    int ola_hop_size;
    mpvx_wsola_t *rust_wsola;
    float *in_interleaved;
    int in_frames;
    int in_cap;
    float *out_interleaved;
    int out_frames;
    int out_cap;
    bool final_flush;
};

void mp_scaletempo2_destroy(struct mp_scaletempo2 *p);
void mp_scaletempo2_reset(struct mp_scaletempo2 *p);
void mp_scaletempo2_init(struct mp_scaletempo2 *p, int channels, int rate);
double mp_scaletempo2_get_latency(struct mp_scaletempo2 *p, double playback_rate);
int mp_scaletempo2_fill_input_buffer(struct mp_scaletempo2 *p,
    uint8_t **planes, int frame_size, double playback_rate);
void mp_scaletempo2_set_final(struct mp_scaletempo2 *p);
int mp_scaletempo2_fill_buffer(struct mp_scaletempo2 *p,
    float **dest, int dest_size, double playback_rate);
bool mp_scaletempo2_frames_available(struct mp_scaletempo2 *p, double playback_rate);

#endif /* MPV_AF_SCALETEMPO2_INTERNALS_H */
