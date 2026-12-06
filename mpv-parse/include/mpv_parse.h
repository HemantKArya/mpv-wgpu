#ifndef MPV_PARSE_H
#define MPV_PARSE_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MpvEdlDoc MpvEdlDoc;
typedef struct MpvLineBuf MpvLineBuf;
typedef struct MpvRegexSet MpvRegexSet;

void mpv_parse_free_str(char *s);

/* Non-mutating JSON parser (RFC 8259 + UTF-16 surrogates + mpv lenient extensions) */
typedef struct MpvJsonVisitor {
    void (*on_null)(void *dst);
    void (*on_bool)(void *dst, bool val);
    void (*on_int)(void *dst, int64_t val);
    void (*on_double)(void *dst, double val);
    void (*on_string)(void *ctx, void *dst, const char *s, size_t len);
    void *(*on_array)(void *ctx, void *dst, size_t count); /* returns void *items_ptr */
    void *(*array_item_ptr)(void *items_ptr, size_t idx);
    void *(*on_object)(void *ctx, void *dst, size_t count); /* returns void *kvs_ptr */
    void *(*object_entry_val_ptr)(void *ctx, void *kvs_ptr, size_t idx, const char *k, size_t klen);
} MpvJsonVisitor;

bool mpv_parse_json_node(const char *src, size_t src_len, int32_t max_depth,
                         void *user_ctx, void *root_dst, const MpvJsonVisitor *visitor,
                         size_t *out_consumed);
char *mpv_parse_json_escape(const uint8_t *s, size_t len, size_t *out_len);

/* Netscape/Mozilla cookies.txt parser */
char *mpv_parse_cookies_to_lavf(const uint8_t *data, size_t len, size_t *out_len);

/* Dynamic heap-backed line buffer (replaces 2 MiB fixed buffers) */
MpvLineBuf *mpv_parse_linebuf_create(void);
void mpv_parse_linebuf_clear(MpvLineBuf *lb);
bool mpv_parse_linebuf_push_bytes(MpvLineBuf *lb, const uint8_t *data, size_t len);
int32_t mpv_parse_linebuf_push_utf16(MpvLineBuf *lb, uint16_t unit, uint16_t *pending_hi); /* 1=EOL, 0=more, -1=err */
const char *mpv_parse_linebuf_finalize(MpvLineBuf *lb, size_t *out_len);
void mpv_parse_linebuf_destroy(MpvLineBuf *lb);

/* EDL v0 safe parser (unbounded params per line) */
MpvEdlDoc *mpv_parse_edl_create(const uint8_t *data, size_t len);
size_t mpv_parse_edl_record_count(const MpvEdlDoc *doc);
bool mpv_parse_edl_record_is_header(const MpvEdlDoc *doc, size_t rec_idx);
size_t mpv_parse_edl_record_param_count(const MpvEdlDoc *doc, size_t rec_idx);
const char *mpv_parse_edl_param_name(const MpvEdlDoc *doc, size_t rec_idx, size_t p_idx, size_t *out_len);
const char *mpv_parse_edl_param_val(const MpvEdlDoc *doc, size_t rec_idx, size_t p_idx, size_t *out_len);
void mpv_parse_edl_destroy(MpvEdlDoc *doc);

/* Safe bounds-checked EBML primitives */
bool mpv_parse_ebml_id(const uint8_t *data, size_t len, uint32_t *out_id, int32_t *out_len);
bool mpv_parse_ebml_length(const uint8_t *data, size_t len, uint64_t *out_val, int32_t *out_len);
bool mpv_parse_ebml_signed_length(const uint8_t *data, size_t len, int64_t *out_val, int32_t *out_len);
bool mpv_parse_ebml_uint(const uint8_t *data, size_t len, uint64_t *out_val);
bool mpv_parse_ebml_sint(const uint8_t *data, size_t len, int64_t *out_val);
ptrdiff_t mpv_parse_ebml_find_cluster(const uint8_t *data, size_t len);

/* Linear-time regex set for subtitle filtering */
MpvRegexSet *mpv_parse_regex_create(const char *const *patterns, size_t count);
int32_t mpv_parse_regex_first_match(const MpvRegexSet *set, const char *text, size_t len);
void mpv_parse_regex_destroy(MpvRegexSet *set);

#ifdef __cplusplus
}
#endif

#endif /* MPV_PARSE_H */
