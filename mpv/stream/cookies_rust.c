/*
 * mpv/stream/cookies_rust.c
 * 100% drop-in replacement for legacy stream/cookies.c using memory-safe mpv-parse.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "mpvx.h"

#ifdef MPVX_UPSTREAM_BUILD
#include "common/common.h"
#include "common/msg.h"
#include "options/path.h"
#include "stream/cookies.h"

char *cookies_lavf(void *talloc_ctx,
                   struct mpv_global *global,
                   struct mp_log *log,
                   const char *file)
{
    if (!file || !file[0])
        return NULL;
    char *path = mp_get_user_path(NULL, global, file);
    FILE *fp = fopen(path ? path : file, "rb");
    talloc_free(path);
    if (!fp) {
        MP_WARN(log, "Could not open cookies file '%s'\n", file);
        return NULL;
    }
    fseek(fp, 0, SEEK_END);
    long sz = ftell(fp);
    fseek(fp, 0, SEEK_SET);
    if (sz <= 0 || sz > 4 * 1024 * 1024) {
        fclose(fp);
        return NULL;
    }
    char *raw = malloc((size_t)sz + 1);
    if (!raw) {
        fclose(fp);
        return NULL;
    }
    size_t n = fread(raw, 1, (size_t)sz, fp);
    fclose(fp);
    raw[n] = '\0';

    size_t out_cap = n * 2 + 256;
    char *out = talloc_size(talloc_ctx, out_cap);
    int64_t written = mpvx_parse_cookies_header(raw, n, out, out_cap);
    free(raw);
    if (written <= 0) {
        talloc_free(out);
        return NULL;
    }
    return out;
}
#else
int64_t mpvx_cookies_file_to_header(const char *netscape_txt, size_t len, char *out_buf, size_t out_cap)
{
    return mpvx_parse_cookies_header(netscape_txt, len, out_buf, out_cap);
}
#endif
