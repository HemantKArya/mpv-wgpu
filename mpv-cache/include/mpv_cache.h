#ifndef MPV_CACHE_H
#define MPV_CACHE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MpvCachePool MpvCachePool;
typedef struct MpvCacheSpool MpvCacheSpool;

typedef void (*MpvCacheFreeFn)(void *ptr);

/* 8-way sharded thread-safe packet freelist with per-shard RAM cap */
MpvCachePool *mpv_cache_pool_create(size_t per_shard_cap);
bool mpv_cache_pool_push(const MpvCachePool *pool, void *ptr);
void *mpv_cache_pool_pop(const MpvCachePool *pool);
void mpv_cache_pool_drain(const MpvCachePool *pool, MpvCacheFreeFn free_cb);
void mpv_cache_pool_destroy(MpvCachePool *pool, MpvCacheFreeFn free_cb);

/* Indexed buffered disk spool (unlink_mode: 2=immediate, 1=whendone, 0=no) */
MpvCacheSpool *mpv_cache_spool_create(const char *cache_dir, int32_t unlink_mode);
int64_t mpv_cache_spool_write_record(MpvCacheSpool *spool, const uint8_t *data, size_t len);
int64_t mpv_cache_spool_record_len(const MpvCacheSpool *spool, uint64_t pos); /* < 0 if missing */
int32_t mpv_cache_spool_read_record(MpvCacheSpool *spool, uint64_t pos, uint8_t *out_buf, size_t max_len);
uint64_t mpv_cache_spool_size(const MpvCacheSpool *spool);
void mpv_cache_spool_destroy(MpvCacheSpool *spool);

#ifdef __cplusplus
}
#endif

#endif /* MPV_CACHE_H */
