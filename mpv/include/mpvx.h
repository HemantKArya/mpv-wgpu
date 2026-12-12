#ifndef MPVX_H
#define MPVX_H

#include <stddef.h>
#include <stdint.h>
#include <stdbool.h>

#ifdef __cplusplus
extern "C" {
#endif

#define MPVX_ABI_VERSION 1u

typedef enum mpvx_status {
    MPVX_OK = 0,
    MPVX_ERR_INVALID_ARG = -1,
    MPVX_ERR_NETWORK = -2,
    MPVX_ERR_TIMEOUT = -3,
    MPVX_ERR_EOF = -4,
    MPVX_ERR_IO = -5,
    MPVX_ERR_PARSE = -6,
    MPVX_ERR_FULL = -7,
    MPVX_ERR_EMPTY = -8,
    MPVX_ERR_CRYPTO = -9,
    MPVX_ERR_INTERNAL = -10,
    MPVX_ERR_PANIC = -11
} mpvx_status_t;

/* Core runtime lifecycle & error reporting */
mpvx_status_t mpvx_init(uint32_t worker_threads);
uint32_t mpvx_abi_version(void);
const char *mpvx_last_error(void);

/* ============================================================================
 * 1. mpv-net: Async HTTP/2+3 Streamer, ABR, Proxy, AES-CTR/CBC
 * ========================================================================== */

typedef struct mpvx_net_stream mpvx_net_stream_t;

typedef struct mpvx_net_config {
    uint32_t connect_timeout_ms;
    uint32_t read_timeout_ms;
    uint32_t max_retries;
    uint32_t base_backoff_ms;
    uint32_t max_backoff_ms;
    bool enable_http3;
    bool enable_http2;
    const char *user_agent;
    const char *proxy_url;
    const char *no_proxy;
} mpvx_net_config_t;

typedef struct mpvx_net_stats {
    uint64_t bytes_downloaded;
    uint64_t reconnect_count;
    uint64_t retry_count;
    uint64_t content_length; /* UINT64_MAX if unknown */
    uint32_t active_http_version; /* 11, 20, or 30 */
    bool seekable;
} mpvx_net_stats_t;

mpvx_net_stream_t *mpvx_net_open(const char *url, const mpvx_net_config_t *cfg);
int64_t mpvx_net_read(mpvx_net_stream_t *stream, uint8_t *buf, size_t len);
mpvx_status_t mpvx_net_seek(mpvx_net_stream_t *stream, uint64_t offset);
mpvx_status_t mpvx_net_stats(const mpvx_net_stream_t *stream, mpvx_net_stats_t *out_stats);
void mpvx_net_close(mpvx_net_stream_t *stream);

/* AES-128-CBC / AES-128-CTR decryption helpers */
mpvx_status_t mpvx_crypto_aes128_cbc_decrypt(
    const uint8_t key[16],
    const uint8_t iv[16],
    const uint8_t *in_buf,
    size_t in_len,
    uint8_t *out_buf,
    size_t *out_len
);

mpvx_status_t mpvx_crypto_aes128_ctr_apply(
    const uint8_t key[16],
    const uint8_t iv[16],
    uint64_t byte_offset,
    uint8_t *data,
    size_t len
);

/* ============================================================================
 * 2. mpv-cache: Sharded Packet Freelist & Indexed Disk Spool Cache
 * ========================================================================== */

typedef struct mpvx_packet_pool mpvx_packet_pool_t;
typedef struct mpvx_disk_spool mpvx_disk_spool_t;

mpvx_packet_pool_t *mpvx_pool_create(size_t max_bytes, uint32_t shards);
uint8_t *mpvx_pool_alloc(mpvx_packet_pool_t *pool, size_t size, size_t *out_cap);
void mpvx_pool_free(mpvx_packet_pool_t *pool, uint8_t *ptr, size_t cap);
size_t mpvx_pool_bytes_in_use(const mpvx_packet_pool_t *pool);
void mpvx_pool_destroy(mpvx_packet_pool_t *pool);

mpvx_disk_spool_t *mpvx_spool_open(const char *path, uint64_t max_bytes);
mpvx_status_t mpvx_spool_write(mpvx_disk_spool_t *spool, uint64_t stream_offset, const uint8_t *data, size_t len);
int64_t mpvx_spool_read(mpvx_disk_spool_t *spool, uint64_t stream_offset, uint8_t *out_buf, size_t len);
void mpvx_spool_close(mpvx_disk_spool_t *spool);

/* ============================================================================
 * 3. mpv-audio: Lock-Free SPSC Ring Buffer & SIMD WSOLA (scaletempo2)
 * ========================================================================== */

typedef struct mpvx_audio_ring mpvx_audio_ring_t;
typedef struct mpvx_wsola mpvx_wsola_t;

mpvx_audio_ring_t *mpvx_audio_ring_create(size_t capacity_samples);
size_t mpvx_audio_ring_write(mpvx_audio_ring_t *ring, const float *samples, size_t count);
size_t mpvx_audio_ring_read(mpvx_audio_ring_t *ring, float *out_samples, size_t count);
size_t mpvx_audio_ring_available(const mpvx_audio_ring_t *ring);
void mpvx_audio_ring_destroy(mpvx_audio_ring_t *ring);

mpvx_wsola_t *mpvx_wsola_create(uint32_t sample_rate, uint32_t channels, double playback_rate);
mpvx_status_t mpvx_wsola_set_rate(mpvx_wsola_t *wsola, double playback_rate);
int64_t mpvx_wsola_process(
    mpvx_wsola_t *wsola,
    const float *in_interleaved,
    size_t in_frames,
    float *out_interleaved,
    size_t out_capacity_frames
);
void mpvx_wsola_reset(mpvx_wsola_t *wsola);
void mpvx_wsola_destroy(mpvx_wsola_t *wsola);

/* ============================================================================
 * 4. mpv-parse: Safe JSON, Cookie, Playlist, EDL, EBML & Linear Regex
 * ========================================================================== */

typedef struct mpvx_regex mpvx_regex_t;

mpvx_status_t mpvx_parse_json_validate(const char *input, size_t len, uint32_t max_depth);
mpvx_regex_t *mpvx_regex_compile(const char *pattern);
int32_t mpvx_regex_is_match(const mpvx_regex_t *re, const char *text, size_t len);
void mpvx_regex_free(mpvx_regex_t *re);

/* Parse EBML VINT at buf[0..len]; returns bytes consumed (>0) or negative status */
int32_t mpvx_ebml_read_vint(const uint8_t *buf, size_t len, uint64_t *out_value);
int64_t mpvx_parse_cookies_header(const char *netscape_txt, size_t len, char *out_buf, size_t out_cap);

/* ============================================================================
 * 5. mpv-ipc: Multi-Client Async JSON IPC Server with Bounded Backpressure
 * ========================================================================== */

typedef struct mpvx_ipc_server mpvx_ipc_server_t;

typedef void (*mpvx_ipc_command_cb)(
    uint64_t client_id,
    const char *json_cmd,
    size_t json_len,
    void *userdata
);

mpvx_ipc_server_t *mpvx_ipc_start(
    const char *socket_path,
    size_t per_client_queue_capacity,
    mpvx_ipc_command_cb on_command,
    void *userdata
);
mpvx_status_t mpvx_ipc_send_client(mpvx_ipc_server_t *srv, uint64_t client_id, const char *json, size_t len);
mpvx_status_t mpvx_ipc_broadcast_event(mpvx_ipc_server_t *srv, const char *json, size_t len);
size_t mpvx_ipc_client_count(const mpvx_ipc_server_t *srv);
void mpvx_ipc_stop(mpvx_ipc_server_t *srv);


/* ============================================================================
 * 6. Native 4-Tier Hover Seek-Preview Engine (RAM -> Storyboard -> Spool -> Worker)
 * ========================================================================== */

typedef struct mpvx_preview mpvx_preview_t;

typedef enum mpvx_preview_tier {
    MPVX_PREVIEW_SKIPPED = 0,
    MPVX_PREVIEW_RAM_HIT = 1,
    MPVX_PREVIEW_STORYBOARD = 2,
    MPVX_PREVIEW_DEMUX_CACHE = 3,
    MPVX_PREVIEW_WORKER = 4
} mpvx_preview_tier_t;

typedef struct mpvx_preview_result {
    mpvx_preview_tier_t tier;
    uint64_t bucket;
    uint32_t x;
    uint32_t y;
    uint32_t width;
    uint32_t height;
    size_t byte_len;
} mpvx_preview_result_t;

mpvx_preview_t *mpvx_preview_create(uint32_t max_dim, size_t max_tiles, size_t max_ram_bytes, int32_t network_policy);
size_t mpvx_preview_load_vtt(mpvx_preview_t *prev, const char *vtt_text, size_t len);
mpvx_status_t mpvx_preview_put_tile(mpvx_preview_t *prev, double ts_secs, uint32_t w, uint32_t h, const uint8_t *data, size_t len);
mpvx_status_t mpvx_preview_query(mpvx_preview_t *prev, double ts_secs, bool is_network, bool in_cache, mpvx_preview_result_t *out_res);
/* Returns required size for NULL or short output, copied size on success,
 * or a negative status. No bytes are written to a short buffer. */
int64_t mpvx_preview_copy_tile(mpvx_preview_t *prev, double ts_secs, uint8_t *out, size_t capacity);
int64_t mpvx_preview_copy_storyboard_uri(mpvx_preview_t *prev, double ts_secs, char *out, size_t capacity);
int32_t mpvx_abr_select_rendition(int32_t mode, int64_t min_bps, int64_t max_bps, double measured_bps, double buffer_secs, const int64_t *bitrates, size_t count, int32_t current_idx);
void mpvx_preview_destroy(mpvx_preview_t *prev);

#ifdef __cplusplus
}
#endif

#endif /* MPVX_H */
