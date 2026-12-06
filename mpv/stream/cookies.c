/*
 * HTTP Cookies
 * Reads Netscape and Mozilla cookies.txt files
 */

#include <string.h>

#include "mpv_parse.h"

#include "stream/stream.h"
#include "cookies.h"
#include "common/msg.h"

// Return a cookies string as expected by lavf (libavformat/http.c) and mpv-net.
char *cookies_lavf(void *talloc_ctx,
                   struct mpv_global *global,
                   struct mp_log *log,
                   const char *file)
{
    if (!file || !file[0])
        return talloc_strdup(talloc_ctx, "");

    void *tmp = talloc_new(NULL);
    mp_verbose(log, "Loading cookie file: %s\n", file);
    bstr data = stream_read_file2(file, tmp,
                                  STREAM_READ_FILE_FLAGS_DEFAULT & ~STREAM_LOCAL_FS_ONLY,
                                  global, 1000000);
    if (!data.start) {
        mp_verbose(log, "Error reading\n");
        talloc_free(tmp);
        return talloc_strdup(talloc_ctx, "");
    }

    size_t out_len = 0;
    char *parsed = mpv_parse_cookies_to_lavf(data.start, data.len, &out_len);
    talloc_free(tmp);
    if (!parsed)
        return talloc_strdup(talloc_ctx, "");

    char *res = talloc_strndup(talloc_ctx, parsed, out_len);
    mpv_parse_free_str(parsed);
    return res;
}
