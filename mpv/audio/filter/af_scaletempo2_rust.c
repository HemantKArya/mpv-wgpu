#include "audio/filter/af_scaletempo2_internals.h"
#include "mpv_audio.h"

static MpvAudioScaletempo2Opts to_ffi_opts(const struct mp_scaletempo2_opts *o)
{
    if (!o) {
        return (MpvAudioScaletempo2Opts){
            .min_playback_rate = 0.25f,
            .max_playback_rate = 8.0f,
            .ola_window_size_ms = 12.0f,
            .wsola_search_interval_ms = 40.0f,
        };
    }
    return (MpvAudioScaletempo2Opts){
        .min_playback_rate = o->min_playback_rate,
        .max_playback_rate = o->max_playback_rate,
        .ola_window_size_ms = o->ola_window_size_ms,
        .wsola_search_interval_ms = o->wsola_search_interval_ms,
    };
}

static void ensure_ctx(struct mp_scaletempo2 *p)
{
    if (!p->rust) {
        MpvAudioScaletempo2Opts opts = to_ffi_opts(p->opts);
        p->rust = mpv_audio_wsola_create(&opts);
    }
}

void mp_scaletempo2_destroy(struct mp_scaletempo2 *p)
{
    if (p && p->rust) {
        mpv_audio_wsola_destroy(p->rust);
        p->rust = NULL;
    }
}

void mp_scaletempo2_reset(struct mp_scaletempo2 *p)
{
    if (p && p->rust)
        mpv_audio_wsola_reset(p->rust);
}

void mp_scaletempo2_init(struct mp_scaletempo2 *p, int channels, int rate)
{
    ensure_ctx(p);
    MpvAudioScaletempo2Opts opts = to_ffi_opts(p->opts);
    mpv_audio_wsola_init(p->rust, channels, rate, &opts);
    p->channels = mpv_audio_wsola_channels(p->rust);
    p->ola_hop_size = mpv_audio_wsola_ola_hop_size(p->rust);
}

double mp_scaletempo2_get_latency(struct mp_scaletempo2 *p, double playback_rate)
{
    return (p && p->rust) ? mpv_audio_wsola_get_latency(p->rust, playback_rate) : 0.0;
}

int mp_scaletempo2_fill_input_buffer(struct mp_scaletempo2 *p,
    uint8_t **planes, int frame_size, double playback_rate)
{
    if (!p || !p->rust)
        return 0;
    return mpv_audio_wsola_fill_input(p->rust, (const uint8_t *const *)planes,
                                      frame_size, playback_rate);
}

void mp_scaletempo2_set_final(struct mp_scaletempo2 *p)
{
    if (p && p->rust)
        mpv_audio_wsola_set_final(p->rust);
}

int mp_scaletempo2_fill_buffer(struct mp_scaletempo2 *p,
    float **dest, int dest_size, double playback_rate)
{
    if (!p || !p->rust)
        return 0;
    return mpv_audio_wsola_fill_output(p->rust, (float *const *)dest,
                                       dest_size, playback_rate);
}

bool mp_scaletempo2_frames_available(struct mp_scaletempo2 *p, double playback_rate)
{
    return (p && p->rust) ? mpv_audio_wsola_frames_available(p->rust, playback_rate) : false;
}
