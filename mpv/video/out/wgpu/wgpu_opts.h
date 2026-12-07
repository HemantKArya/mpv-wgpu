#pragma once

#include <stdbool.h>
#include "misc/bstr.h"
#include "options/m_option.h"

struct wgpu_opts {
    int backend;
    int power_pref;
    int scale_algo;
    int tone_map;
    int hdr_mode;
    bool deband;
    float deband_threshold;
    float deband_range;
    int deband_iterations;
    bool allow_sw;
    bool vsync;
    bool zero_copy;
    bool debug;
    bool headless;
    bool interpolation;
    bool hdr_compute_peak;
    char *shader_path;
    struct m_color background_color;
};

extern const struct m_sub_options wgpu_conf;
