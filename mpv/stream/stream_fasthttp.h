#pragma once

#include <libavformat/avio.h>
#include <libavutil/dict.h>

struct demuxer;
struct mpv_global;
struct mp_log;
struct mp_network_opts;

char *mp_fasthttp_extract_cookie_header(void *ta_parent,
                                        struct mpv_global *global,
                                        struct mp_log *log,
                                        struct mp_network_opts *net_opts,
                                        const char *url);

int mp_fasthttp_avio_open(struct demuxer *demuxer, AVIOContext **pb_out,
                          void **cookie_out, const char *url, int flags,
                          AVDictionary **options,
                          const char *whitelist, const char *blacklist);
void mp_fasthttp_avio_close(AVIOContext *pb, void *cookie);
