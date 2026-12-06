/*
 * This file is part of mpv.
 */

#include "packet_pool.h"

#include <libavcodec/packet.h>

#include "config.h"
#include "mpv_cache.h"

#include "common/common.h"
#include "common/global.h"
#include "packet.h"

struct demux_packet_pool {
    MpvCachePool *rust;
};

static void free_dp_cb(void *ptr)
{
    free_demux_packet((struct demux_packet *)ptr);
}

static void uninit(void *p)
{
    struct demux_packet_pool *pool = p;
    if (pool->rust) {
        mpv_cache_pool_destroy(pool->rust, free_dp_cb);
        pool->rust = NULL;
    }
}

void demux_packet_pool_init(struct mpv_global *global)
{
    struct demux_packet_pool *pool = talloc_zero(global, struct demux_packet_pool);
    talloc_set_destructor(pool, uninit);
    pool->rust = mpv_cache_pool_create(512);

    mp_assert(!global->packet_pool);
    global->packet_pool = pool;
}

struct demux_packet_pool *demux_packet_pool_get(struct mpv_global *global)
{
    return global->packet_pool;
}

void demux_packet_pool_clear(struct demux_packet_pool *pool)
{
    if (pool && pool->rust)
        mpv_cache_pool_drain(pool->rust, free_dp_cb);
}

void demux_packet_pool_push(struct demux_packet_pool *pool,
                            struct demux_packet *dp)
{
    if (!dp)
        return;
    dp->next = NULL;
    demux_packet_unref(dp);
#if HAVE_DISABLE_PACKET_POOL
    free_demux_packet(dp);
#else
    if (!pool || !pool->rust || !mpv_cache_pool_push(pool->rust, dp))
        free_demux_packet(dp);
#endif
}

void demux_packet_pool_prepend(struct demux_packet_pool *pool,
                               struct demux_packet *head, struct demux_packet *tail)
{
    if (!head)
        return;
    mp_assert(tail);
    mp_assert(head != tail ? !!head->next : !head->next);

    struct demux_packet *cur = head;
    while (cur) {
        struct demux_packet *next = cur->next;
        cur->next = NULL;
#if HAVE_DISABLE_PACKET_POOL
        free_demux_packet(cur);
#else
        if (!pool || !pool->rust || !mpv_cache_pool_push(pool->rust, cur))
            free_demux_packet(cur);
#endif
        cur = next;
    }
}

struct demux_packet *demux_packet_pool_pop(struct demux_packet_pool *pool)
{
    if (!pool || !pool->rust)
        return NULL;
    struct demux_packet *dp = mpv_cache_pool_pop(pool->rust);
    if (dp) {
        dp->next = NULL;
        demux_packet_unref(dp);
    }
    return dp;
}
