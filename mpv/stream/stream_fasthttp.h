#pragma once

#include <libavformat/avio.h>
#include <libavutil/dict.h>

struct demuxer;

int mp_fasthttp_avio_open(struct demuxer *demuxer, AVIOContext **pb_out,
                          void **cookie_out, const char *url, int flags,
                          AVDictionary **options,
                          const char *whitelist, const char *blacklist);
void mp_fasthttp_avio_close(AVIOContext *pb, void *cookie);
