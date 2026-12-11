/*
 * mpv/audio/filter/af_scaletempo2_rust.c
 * 100% drop-in upstream mp_scaletempo2_* implementation backed by mpv-audio SIMD WSOLA.
 */
#include <stdlib.h>
#include <string.h>
#include "af_scaletempo2_internals.h"

void mp_scaletempo2_init(struct mp_scaletempo2 *p, int channels, int rate)
{
    if (!p || channels <= 0 || rate <= 0)
        return;
    mp_scaletempo2_destroy(p);
    p->channels = channels;
    p->samples_per_second = rate;
    float win_ms = (p->opts && p->opts->ola_window_size_ms > 0.0f) ? p->opts->ola_window_size_ms : 12.0f;
    int hop = (int)((rate * win_ms / 1000.0f) * 0.5f);
    p->ola_hop_size = hop > 64 ? hop : 256;
    p->rust_wsola = mpvx_wsola_create((uint32_t)rate, (uint32_t)channels, 1.0);
    p->in_frames = 0;
    p->out_frames = 0;
    p->final_flush = false;
}

void mp_scaletempo2_reset(struct mp_scaletempo2 *p)
{
    if (!p)
        return;
    if (p->rust_wsola)
        mpvx_wsola_reset(p->rust_wsola);
    p->in_frames = 0;
    p->out_frames = 0;
    p->final_flush = false;
}

void mp_scaletempo2_destroy(struct mp_scaletempo2 *p)
{
    if (!p)
        return;
    if (p->rust_wsola) {
        mpvx_wsola_destroy(p->rust_wsola);
        p->rust_wsola = NULL;
    }
    free(p->in_interleaved);
    free(p->out_interleaved);
    p->in_interleaved = NULL;
    p->out_interleaved = NULL;
    p->in_frames = 0;
    p->in_cap = 0;
    p->out_frames = 0;
    p->out_cap = 0;
}

double mp_scaletempo2_get_latency(struct mp_scaletempo2 *p, double playback_rate)
{
    if (!p || playback_rate <= 0.0)
        return 0.0;
    return (double)p->in_frames / playback_rate + (double)p->out_frames;
}

int mp_scaletempo2_fill_input_buffer(struct mp_scaletempo2 *p,
    uint8_t **planes, int frame_size, double playback_rate)
{
    (void)playback_rate;
    if (!p || !planes || frame_size <= 0 || p->channels <= 0)
        return 0;

    int needed = p->in_frames + frame_size;
    if (needed > p->in_cap) {
        int new_cap = needed * 2;
        float *nb = realloc(p->in_interleaved, (size_t)new_cap * (size_t)p->channels * sizeof(float));
        if (!nb)
            return 0;
        p->in_interleaved = nb;
        p->in_cap = new_cap;
    }

    /* Convert mpv planar float planes into interleaved f32 for Rust SIMD WSOLA */
    for (int f = 0; f < frame_size; f++) {
        int dst_base = (p->in_frames + f) * p->channels;
        for (int c = 0; c < p->channels; c++) {
            const float *plane = (const float *)planes[c];
            p->in_interleaved[dst_base + c] = plane[f];
        }
    }
    p->in_frames += frame_size;
    return frame_size;
}

void mp_scaletempo2_set_final(struct mp_scaletempo2 *p)
{
    if (p)
        p->final_flush = true;
}

bool mp_scaletempo2_frames_available(struct mp_scaletempo2 *p, double playback_rate)
{
    (void)playback_rate;
    if (!p)
        return false;
    int min_frames = (int)(p->samples_per_second * 0.036);
    if (min_frames < 256)
        min_frames = 256;
    return p->out_frames > 0 || p->in_frames >= min_frames || (p->final_flush && p->in_frames > 0);
}

int mp_scaletempo2_fill_buffer(struct mp_scaletempo2 *p,
    float **dest, int dest_size, double playback_rate)
{
    if (!p || !p->rust_wsola || !dest || dest_size <= 0 || p->channels <= 0)
        return 0;

    mpvx_wsola_set_rate(p->rust_wsola, playback_rate);

    if (p->in_frames > 0) {
        int want_out = p->out_frames + dest_size + p->in_frames + 2048;
        if (want_out > p->out_cap) {
            float *nb = realloc(p->out_interleaved, (size_t)want_out * (size_t)p->channels * sizeof(float));
            if (!nb)
                return 0;
            p->out_interleaved = nb;
            p->out_cap = want_out;
        }
        int64_t produced = mpvx_wsola_process(
            p->rust_wsola,
            p->in_interleaved,
            (size_t)p->in_frames,
            p->out_interleaved + (size_t)p->out_frames * (size_t)p->channels,
            (size_t)(p->out_cap - p->out_frames)
        );
        p->in_frames = 0;
        if (produced > 0)
            p->out_frames += (int)produced;
    }

    int emit = p->out_frames < dest_size ? p->out_frames : dest_size;
    for (int f = 0; f < emit; f++) {
        int src_base = f * p->channels;
        for (int c = 0; c < p->channels; c++) {
            dest[c][f] = p->out_interleaved[src_base + c];
        }
    }

    if (emit > 0 && emit < p->out_frames) {
        memmove(
            p->out_interleaved,
            p->out_interleaved + (size_t)emit * (size_t)p->channels,
            (size_t)(p->out_frames - emit) * (size_t)p->channels * sizeof(float)
        );
    }
    p->out_frames -= emit;
    return emit;
}
