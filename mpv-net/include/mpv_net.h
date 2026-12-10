#ifndef MPV_NET_H
#define MPV_NET_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MpvNetStream MpvNetStream;
typedef struct MpvNetAbrStream MpvNetAbrStream;
typedef struct MpvNetAesCtr MpvNetAesCtr;
typedef struct MpvNetAesCbc MpvNetAesCbc;

/* Optional signed-URL refresh callback invoked on HTTP 401/403/410.
 * Fill `out_url_buf` with NUL-terminated UTF-8 URL and return true on success. */
typedef bool (*MpvNetUrlRefreshFn)(void *ctx,
                                   const char *failed_url,
                                   uint16_t http_status,
                                   char *out_url_buf,
                                   size_t out_url_buf_len);

typedef struct MpvNetOpenOpts {
    const char *url;
    const char *user_agent;
    const char *referer;
    const char *custom_headers;     /* CRLF-separated HTTP header lines */
    const char *http_proxy;
    double timeout_secs;
    bool tls_verify;
    uint32_t concurrency;           /* Parallel range connections (0 -> default 4) */
    uint32_t chunk_size;            /* Bytes per HTTP range chunk (0 -> default 1 MiB) */
    uint32_t max_cache_bytes;       /* Max RAM cache bytes (0 -> default 24 MiB) */
    bool prefetch_tail;             /* Speculatively prefetch tail bytes for MP4 moov/MKV cues */
    double stall_timeout_secs;      /* Per-read idle stall watchdog (0 -> default 8.0s) */
    int32_t disk_cache_mode;        /* 0 = auto (sequential), 1 = off, 2 = on */
    const char *disk_cache_dir;     /* Nullable -> OS temp directory */
    uint64_t max_disk_cache_bytes;  /* 0 -> default 256 MiB */
    const char *cookie_header;      /* Nullable Cookie header value */
    bool enable_http3;
    MpvNetUrlRefreshFn url_refresh_cb;
    void *url_refresh_ctx;
    const char *no_proxy;           /* Nullable comma-separated proxy bypass list */
    bool proxy_http1_only;          /* Force HTTP/1.1 when using a proxy */
} MpvNetOpenOpts;

typedef struct MpvNetStats {
    uint64_t bytes_downloaded;
    uint64_t cache_hits;
    uint64_t bandwidth_bps;
    uint32_t active_requests;
    uint32_t retries;
    uint32_t seeks;
    int32_t current_variant;
    uint64_t cached_ram_bytes;
    uint64_t cached_disk_bytes;
    uint64_t cached_range_start;
    uint64_t cached_range_end;
    uint32_t reconnects;
    uint32_t stall_recoveries;
    uint32_t url_refreshes;
    bool is_sequential_seekable;
} MpvNetStats;

typedef struct MpvNetVariantInfo {
    uint64_t bandwidth_bps;
    uint32_t width;
    uint32_t height;
    double frame_rate;
} MpvNetVariantInfo;

typedef enum MpvNetAbrMode {
    MPV_NET_ABR_AUTO = 0,
    MPV_NET_ABR_MAX_HEIGHT = 1,
    MPV_NET_ABR_MAX_BITRATE = 2,
    MPV_NET_ABR_MANUAL = 3,
} MpvNetAbrMode;

const char *mpv_net_version(void);
const char *mpv_net_last_error(void);

/* Called on the thread reading the stream. Returning true interrupts only the
 * current read. Already copied bytes may be returned before the interruption. */
typedef bool (*MpvNetReadInterrupt)(void *ctx);

/* Progressive / Range-chunked fast HTTP(S) stream */
MpvNetStream *mpv_net_stream_open(const MpvNetOpenOpts *opts);
int64_t mpv_net_stream_read(MpvNetStream *s, uint8_t *buf, size_t len);
int64_t mpv_net_stream_read_interruptible(MpvNetStream *s, uint8_t *buf, size_t len,
                                       MpvNetReadInterrupt interrupt, void *ctx);
int64_t mpv_net_stream_seek(MpvNetStream *s, uint64_t pos);
int64_t mpv_net_stream_size(const MpvNetStream *s); /* < 0 if unknown */
bool mpv_net_stream_is_seekable(const MpvNetStream *s);
bool mpv_net_stream_cached_range(const MpvNetStream *s, uint64_t *out_start, uint64_t *out_end);
bool mpv_net_stream_update_url(const MpvNetStream *s, const char *new_url);
const char *mpv_net_stream_mime_type(const MpvNetStream *s); /* nullable */
void mpv_net_stream_cancel(const MpvNetStream *s);
void mpv_net_stream_stats(const MpvNetStream *s, MpvNetStats *out);
void mpv_net_stream_close(MpvNetStream *s);

/* Lightweight pooled HTTP(S) fetch for storyboard images or sparse reads.
 * If range_start >= 0 and range_end >= range_start, sends Range: bytes=start-end
 * with Accept-Encoding: identity. Polls *cancel_flag != 0 between chunks.
 * Returns true on 2xx and writes heap-allocated buffer to *out_data and *out_len;
 * caller must free via mpv_net_free_bytes(*out_data, *out_len). */
bool mpv_net_fetch_bytes(const MpvNetOpenOpts *opts,
                         int64_t range_start,
                         int64_t range_end,
                         size_t max_bytes,
                         const volatile uint8_t *cancel_flag,
                         uint8_t **out_data,
                         size_t *out_len);
void mpv_net_free_bytes(uint8_t *data, size_t len);

/* Native HLS/DASH Adaptive Bitrate stream */
MpvNetAbrStream *mpv_net_abr_open(const MpvNetOpenOpts *opts, MpvNetAbrMode mode, uint64_t cap);
int64_t mpv_net_abr_read(MpvNetAbrStream *s, uint8_t *buf, size_t len);
int64_t mpv_net_abr_read_interruptible(MpvNetAbrStream *s, uint8_t *buf, size_t len,
                                       MpvNetReadInterrupt interrupt, void *ctx);
double mpv_net_abr_seek_time(MpvNetAbrStream *s, double target_secs);
double mpv_net_abr_duration(const MpvNetAbrStream *s);
bool mpv_net_abr_is_live(const MpvNetAbrStream *s);
uint32_t mpv_net_abr_variant_count(const MpvNetAbrStream *s);
bool mpv_net_abr_variant_info(const MpvNetAbrStream *s, uint32_t idx, MpvNetVariantInfo *out);
bool mpv_net_abr_set_variant(MpvNetAbrStream *s, int32_t variant_idx); /* -1 = auto */
void mpv_net_abr_cancel(const MpvNetAbrStream *s);
void mpv_net_abr_stats(const MpvNetAbrStream *s, MpvNetStats *out);
void mpv_net_abr_close(MpvNetAbrStream *s);

/* Hardware-accelerated AES-CTR & AES-CBC-PKCS7 with automatic key zeroization */
MpvNetAesCtr *mpv_net_aes_ctr_create(const uint8_t *key, size_t key_len, const uint8_t *iv_16);
void mpv_net_aes_ctr_apply(const MpvNetAesCtr *ctx, uint64_t stream_pos, uint8_t *data, size_t len);
void mpv_net_aes_ctr_destroy(MpvNetAesCtr *ctx);

MpvNetAesCbc *mpv_net_aes_cbc_create(const uint8_t *key_16, const uint8_t *iv_16);
bool mpv_net_aes_cbc_decrypt_blocks(MpvNetAesCbc *ctx, uint8_t *data, size_t len);
int32_t mpv_net_aes_cbc_unpad_len(const uint8_t *plain_blocks, size_t len); /* < 0 if invalid PKCS#7 */
void mpv_net_aes_cbc_destroy(MpvNetAesCbc *ctx);

#ifdef __cplusplus
}
#endif

#endif /* MPV_NET_H */
