/*
 * This file is part of mpv.
 */

#include <limits.h>
#include <stdlib.h>
#include <string.h>

#include "mpv_cache.h"

#include "cache.h"
#include "common/msg.h"
#include "common/av_common.h"
#include "demux.h"
#include "demux/packet_pool.h"
#include "misc/io_utils.h"
#include "options/path.h"
#include "options/m_config.h"
#include "options/m_option.h"

struct demux_cache_opts {
    char *cache_dir;
    int unlink_files;
};

#define OPT_BASE_STRUCT struct demux_cache_opts

const struct m_sub_options demux_cache_conf = {
    .opts = (const struct m_option[]){
        {"demuxer-cache-dir", OPT_STRING(cache_dir), .flags = M_OPT_FILE},
        {"demuxer-cache-unlink-files", OPT_CHOICE(unlink_files,
            {"immediate", 2}, {"whendone", 1}, {"no", 0}),
        },
        {0}
    },
    .size = sizeof(struct demux_cache_opts),
    .defaults = &(const struct demux_cache_opts){
        .unlink_files = 2,
    },
    .change_flags = UPDATE_DEMUXER,
};

struct demux_cache {
    struct mp_log *log;
    struct demux_packet_pool *packet_pool;
    struct demux_cache_opts *opts;
    MpvCacheSpool *spool;
    uint8_t *scratch;
    size_t scratch_cap;
};

struct pkt_header {
    uint32_t data_len;
    uint32_t av_flags;
    uint32_t num_sd;
};

struct sd_header {
    uint32_t av_type;
    uint32_t len;
};

static void cache_destroy(void *p)
{
    struct demux_cache *cache = p;
    if (cache->spool) {
        mpv_cache_spool_destroy(cache->spool);
        cache->spool = NULL;
    }
    free(cache->scratch);
    cache->scratch = NULL;
}

static bool ensure_scratch(struct demux_cache *cache, size_t need)
{
    if (need <= cache->scratch_cap)
        return true;
    size_t new_cap = MPMAX(need, cache->scratch_cap ? cache->scratch_cap * 2 : 65536);
    uint8_t *nb = realloc(cache->scratch, new_cap);
    if (!nb)
        return false;
    cache->scratch = nb;
    cache->scratch_cap = new_cap;
    return true;
}

struct demux_cache *demux_cache_create(struct mpv_global *global,
                                       struct mp_log *log)
{
    struct demux_cache *cache = talloc_zero(NULL, struct demux_cache);
    talloc_set_destructor(cache, cache_destroy);
    cache->opts = mp_get_config_group(cache, global, &demux_cache_conf);
    cache->log = log;
    cache->packet_pool = demux_packet_pool_get(global);

    char *cache_dir = cache->opts->cache_dir;
    if (cache_dir && cache_dir[0]) {
        cache_dir = mp_get_user_path(NULL, global, cache_dir);
    } else {
        cache_dir = mp_find_user_file(NULL, global, "cache", "");
    }

    cache->spool = mpv_cache_spool_create(cache_dir, cache->opts->unlink_files);
    talloc_free(cache_dir);
    if (!cache->spool) {
        MP_ERR(cache, "Failed to create Rust cache temporary spool.\n");
        talloc_free(cache);
        return NULL;
    }

    return cache;
}

uint64_t demux_cache_get_size(struct demux_cache *cache)
{
    return cache && cache->spool ? mpv_cache_spool_size(cache->spool) : 0;
}

int64_t demux_cache_write(struct demux_cache *cache, struct demux_packet *dp)
{
    mp_assert(dp->avpacket);

    if (dp->avpacket->flags & AV_PKT_FLAG_TRUSTED) {
        MP_ERR(cache, "Cannot serialize this packet to cache file.\n");
        return -1;
    }

    mp_assert(!dp->is_cached);
    mp_assert(!dp->is_wrapped_avframe);
    mp_assert(dp->len <= INT32_MAX);
    mp_assert(dp->avpacket->flags >= 0 && dp->avpacket->flags <= INT32_MAX);
    mp_assert(dp->avpacket->side_data_elems >= 0 &&
              dp->avpacket->side_data_elems <= INT32_MAX);

    size_t total_len = sizeof(struct pkt_header) + (size_t)dp->len;
    for (int n = 0; n < dp->avpacket->side_data_elems; n++) {
        AVPacketSideData *sd = &dp->avpacket->side_data[n];
        mp_assert(sd->size <= INT32_MAX);
        mp_assert(sd->type >= 0 && sd->type <= INT32_MAX);
        total_len += sizeof(struct sd_header) + sd->size;
    }

    if (!ensure_scratch(cache, total_len))
        return -1;

    uint8_t *w = cache->scratch;
    struct pkt_header hd = {
        .data_len = dp->len,
        .av_flags = dp->avpacket->flags,
        .num_sd = dp->avpacket->side_data_elems,
    };
    memcpy(w, &hd, sizeof(hd));
    w += sizeof(hd);

    if (dp->len > 0) {
        memcpy(w, dp->buffer, dp->len);
        w += dp->len;
    }

    for (int n = 0; n < dp->avpacket->side_data_elems; n++) {
        AVPacketSideData *sd = &dp->avpacket->side_data[n];
        struct sd_header sd_hd = {
            .av_type = sd->type,
            .len = sd->size,
        };
        memcpy(w, &sd_hd, sizeof(sd_hd));
        w += sizeof(sd_hd);
        if (sd->size > 0) {
            memcpy(w, sd->data, sd->size);
            w += sd->size;
        }
    }

    int64_t pos = mpv_cache_spool_write_record(cache->spool, cache->scratch, total_len);
    if (pos < 0)
        MP_ERR(cache, "Failed to write packet to Rust cache spool.\n");
    return pos;
}

struct demux_packet *demux_cache_read(struct demux_cache *cache, uint64_t pos)
{
    int64_t rlen = mpv_cache_spool_record_len(cache->spool, pos);
    if (rlen < (int64_t)sizeof(struct pkt_header))
        return NULL;

    if (!ensure_scratch(cache, (size_t)rlen))
        return NULL;

    int32_t got = mpv_cache_spool_read_record(cache->spool, pos, cache->scratch, (size_t)rlen);
    if (got != rlen)
        return NULL;

    const uint8_t *r = cache->scratch;
    size_t rem = (size_t)got;

    struct pkt_header hd;
    memcpy(&hd, r, sizeof(hd));
    r += sizeof(hd);
    rem -= sizeof(hd);

    if (hd.data_len > rem)
        return NULL;

    struct demux_packet *dp = new_demux_packet(cache->packet_pool, hd.data_len);
    if (!dp)
        return NULL;

    if (hd.data_len > 0) {
        memcpy(dp->buffer, r, hd.data_len);
        r += hd.data_len;
        rem -= hd.data_len;
    }
    dp->avpacket->flags = hd.av_flags;

    for (uint32_t n = 0; n < hd.num_sd; n++) {
        if (rem < sizeof(struct sd_header))
            goto fail;
        struct sd_header sd_hd;
        memcpy(&sd_hd, r, sizeof(sd_hd));
        r += sizeof(sd_hd);
        rem -= sizeof(sd_hd);

        if (sd_hd.len > INT_MAX || sd_hd.len > rem)
            goto fail;
        uint8_t *sd = av_packet_new_side_data(dp->avpacket, sd_hd.av_type, sd_hd.len);
        if (!sd)
            goto fail;
        if (sd_hd.len > 0) {
            memcpy(sd, r, sd_hd.len);
            r += sd_hd.len;
            rem -= sd_hd.len;
        }
    }

    return dp;

fail:
    talloc_free(dp);
    return NULL;
}
