/* SPDX-License-Identifier: LGPL-2.1-or-later
 * One worker owns each zero-initialized preview. See README for lifetime.
 */
#ifndef MPVX_PREVIEW_H
#define MPVX_PREVIEW_H
#include <mpv/client.h>
#include <math.h>
#include <stdbool.h>

typedef struct {
    mpv_handle *player;
    mpv_node image;
    double bucket;
} mpvx_preview;

static inline void mpvx_preview_close(mpvx_preview *p)
{
    mpv_free_node_contents(&p->image);
    if (p->player)
        mpv_terminate_destroy(p->player);
    *p = (mpvx_preview){0};
}

static inline int mpvx_preview_wait(mpvx_preview *p, double timeout)
{
    double end = mpv_get_time_us(p->player) / 1e6 + timeout;
    for (;;) {
        double left = end - mpv_get_time_us(p->player) / 1e6;
        if (left <= 0)
            return MPV_ERROR_GENERIC;
        mpv_event *e = mpv_wait_event(p->player, left);
        switch (e->event_id) {
        case MPV_EVENT_PLAYBACK_RESTART:
            return 0;
        case MPV_EVENT_NONE:
        case MPV_EVENT_SHUTDOWN:
        case MPV_EVENT_QUEUE_OVERFLOW:
        case MPV_EVENT_END_FILE:
            return MPV_ERROR_GENERIC;
        default:
            break;
        }
    }
}

// Configure routing and headers through player before calling open.
// Ownership transfers even on failure. Pass NULL for a default player.
static inline int mpvx_preview_open(mpvx_preview *p, mpv_handle *player,
                                    const char *url)
{
    p->player = player ? player : mpv_create();
    if (!p->player)
        return MPV_ERROR_NOMEM;
    // Builds without Lua do not expose the optional ytdl hook.
    int hook = mpv_set_option_string(p->player, "ytdl", "no");
    if (hook < 0 && hook != MPV_ERROR_OPTION_NOT_FOUND)
        return hook;
    const char *opts[][2] = {
        {"vo","null"}, {"audio","no"}, {"sub","no"}, {"pause","yes"},
        {"load-scripts","no"},  {"hwdec","no"},
        {"video-sync","audio"}, {"vd-lavc-threads","2"}, {"keep-open","yes"},
        {"cache","no"}, {"demuxer-max-bytes","4MiB"},
        {"demuxer-max-back-bytes","0"}, {"demuxer-readahead-secs","0"},
        {"vf","lavfi=[scale=256:144:force_original_aspect_ratio=decrease:force_divisible_by=2]"},
        {NULL,NULL}
    };
    for (int i = 0; opts[i][0]; i++) {
        int rc = mpv_set_option_string(p->player, opts[i][0], opts[i][1]);
        if (rc < 0)
            return rc;
    }
    int rc = mpv_initialize(p->player);
    if (rc < 0)
        return rc;
    const char *load[] = {"loadfile", url, NULL};
    rc = mpv_command(p->player, load);
    return rc < 0 ? rc : mpvx_preview_wait(p, 10);
}

// The caller borrows p->image until the next different bucket or close.
// After an error close before reuse, so stale seek events cannot be consumed.
static inline int mpvx_preview_get(mpvx_preview *p, double seconds)
{
    if (!isfinite(seconds) || seconds < 0 || seconds > 1e10)
        return MPV_ERROR_INVALID_PARAMETER;
    double bucket = (int64_t)(seconds * 2) * 0.5;
    if (p->image.format == MPV_FORMAT_NODE_MAP && p->bucket == bucket)
        return 0;
    mpv_free_node_contents(&p->image);
    p->image = (mpv_node){0};
    p->bucket = bucket;
    mpv_node args[] = {
        {.format=MPV_FORMAT_STRING, .u.string="seek"},
        {.format=MPV_FORMAT_DOUBLE, .u.double_=bucket},
        {.format=MPV_FORMAT_STRING, .u.string="absolute+keyframes"},
    };
    mpv_node_list list = {.values=args, .num=3};
    mpv_node cmd = {.format=MPV_FORMAT_NODE_ARRAY, .u.list=&list};
    int rc = mpv_command_node(p->player, &cmd, NULL);
    if (rc < 0 || (rc = mpvx_preview_wait(p, 5)) < 0)
        return rc;
    const char *shot[] = {"screenshot-raw", "video", "rgba", NULL};
    return mpv_command_ret(p->player, shot, &p->image);
}
#endif
