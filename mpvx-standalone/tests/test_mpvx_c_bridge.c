#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "mpvx.h"

/* Minimal mock symbols for C11 ABI & bridge compile/link verification without Cargo */
mpvx_status_t mpvx_init(uint32_t worker_threads) { (void)worker_threads; return MPVX_OK; }
uint32_t mpvx_abi_version(void) { return MPVX_ABI_VERSION; }
const char *mpvx_last_error(void) { return ""; }

static int dummy_net_obj;
static int dummy_spool_obj;
static uint8_t mock_payload[] = "mpvx-stream-ok";

mpvx_net_stream_t *mpvx_net_open(const char *url, const mpvx_net_config_t *cfg) {
    (void)url; (void)cfg;
    return (mpvx_net_stream_t *)&dummy_net_obj;
}
int64_t mpvx_net_read(mpvx_net_stream_t *s, uint8_t *buf, size_t len) {
    (void)s;
    size_t n = sizeof(mock_payload) - 1;
    if (len < n) n = len;
    memcpy(buf, mock_payload, n);
    return (int64_t)n;
}
mpvx_status_t mpvx_net_seek(mpvx_net_stream_t *s, uint64_t off) { (void)s; (void)off; return MPVX_OK; }
mpvx_status_t mpvx_net_stats(const mpvx_net_stream_t *s, mpvx_net_stats_t *out) {
    (void)s;
    memset(out, 0, sizeof(*out));
    out->content_length = sizeof(mock_payload) - 1;
    out->active_http_version = 30;
    out->seekable = true;
    return MPVX_OK;
}
void mpvx_net_close(mpvx_net_stream_t *s) { (void)s; }

mpvx_disk_spool_t *mpvx_spool_open(const char *path, uint64_t max_bytes) {
    (void)path; (void)max_bytes;
    return (mpvx_disk_spool_t *)&dummy_spool_obj;
}
mpvx_status_t mpvx_spool_write(mpvx_disk_spool_t *s, uint64_t off, const uint8_t *d, size_t len) {
    (void)s; (void)off; (void)d; (void)len;
    return MPVX_OK;
}
int64_t mpvx_spool_read(mpvx_disk_spool_t *s, uint64_t off, uint8_t *out, size_t len) {
    (void)s; (void)off; (void)out; (void)len;
    return MPVX_ERR_EMPTY;
}
void mpvx_spool_close(mpvx_disk_spool_t *s) { (void)s; }

/* Include the C11 stream bridge directly for verification */
typedef struct mpvx_stream_priv mpvx_stream_priv_t;
mpvx_stream_priv_t *mpvx_stream_bridge_open(const char *url, const char *spool_path, uint64_t spool_max_bytes);
int64_t mpvx_stream_bridge_read(mpvx_stream_priv_t *priv, uint8_t *buf, size_t len);
mpvx_status_t mpvx_stream_bridge_seek(mpvx_stream_priv_t *priv, uint64_t offset);
void mpvx_stream_bridge_close(mpvx_stream_priv_t *priv);

int main(void) {
    assert(mpvx_abi_version() == 1u);
    mpvx_stream_priv_t *st = mpvx_stream_bridge_open("https://example.com/live.m3u8", "/tmp/spool.bin", 1048576);
    assert(st != NULL);
    uint8_t buf[64];
    int64_t n = mpvx_stream_bridge_read(st, buf, sizeof(buf));
    assert(n == 14);
    assert(memcmp(buf, "mpvx-stream-ok", 14) == 0);
    assert(mpvx_stream_bridge_seek(st, 0) == MPVX_OK);
    mpvx_stream_bridge_close(st);
    printf("C11 mpvx FFI & stream bridge verification PASSED.\n");
    return 0;
}
