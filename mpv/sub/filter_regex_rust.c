/*
 * mpv/sub/filter_regex_rust.c
 * 100% drop-in O(n) ReDoS-safe replacement for legacy POSIX sub/filter_regex.c.
 */
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include "mpvx.h"

mpvx_regex_t *sd_filter_regex_rust_compile(const char *pattern);
bool sd_filter_regex_rust_match(const mpvx_regex_t *re, const char *text, size_t len);
void sd_filter_regex_rust_free(mpvx_regex_t *re);

mpvx_regex_t *sd_filter_regex_rust_compile(const char *pattern)
{
    if (!pattern)
        return NULL;
    /* Prepend (?im) for exact parity with upstream REG_ICASE | REG_NEWLINE */
    size_t len = strlen(pattern);
    char *wrapped = malloc(len + 6);
    if (!wrapped)
        return NULL;
    memcpy(wrapped, "(?im)", 5);
    memcpy(wrapped + 5, pattern, len + 1);
    mpvx_regex_t *re = mpvx_regex_compile(wrapped);
    free(wrapped);
    return re;
}

bool sd_filter_regex_rust_match(const mpvx_regex_t *re, const char *text, size_t len)
{
    if (!re || !text)
        return false;
    return mpvx_regex_is_match(re, text, len) == 1;
}

void sd_filter_regex_rust_free(mpvx_regex_t *re)
{
    mpvx_regex_free(re);
}

#ifdef MPVX_UPSTREAM_BUILD
#include "common/common.h"
#include "common/msg.h"
#include "misc/bstr.h"
#include "options/options.h"
#include "sub/sd.h"

struct priv {
    int offset;
    mpvx_regex_t **regexes;
    int num_regexes;
};

static bool rf_init(struct sd_filter *ft)
{
    if (strcmp(ft->codec, "ass") != 0 || !ft->opts->rf_enable)
        return false;
    struct priv *p = talloc_zero(ft, struct priv);
    ft->priv = p;

    for (int n = 0; ft->opts->rf_items && ft->opts->rf_items[n]; n++) {
        mpvx_regex_t *re = sd_filter_regex_rust_compile(ft->opts->rf_items[n]);
        if (!re) {
            MP_ERR(ft, "Regular expression error: '%s' (%s)\n",
                   ft->opts->rf_items[n], mpvx_last_error());
            continue;
        }
        MP_TARRAY_APPEND(p, p->regexes, p->num_regexes, re);
    }
    if (!p->num_regexes)
        return false;
    p->offset = sd_ass_fmt_offset(ft->event_format);
    return true;
}

static void rf_uninit(struct sd_filter *ft)
{
    struct priv *p = ft->priv;
    for (int n = 0; n < p->num_regexes; n++)
        sd_filter_regex_rust_free(p->regexes[n]);
}

static struct demux_packet *rf_filter(struct sd_filter *ft, struct demux_packet *pkt)
{
    struct priv *p = ft->priv;
    char *text = bstrto0(NULL, sd_ass_pkt_text(ft, pkt, p->offset));
    bool drop = false;
    if (ft->opts->rf_plain)
        sd_ass_to_plaintext(&text, text);
    size_t tlen = strlen(text);
    for (int n = 0; n < p->num_regexes; n++) {
        if (sd_filter_regex_rust_match(p->regexes[n], text, tlen)) {
            int level = ft->opts->rf_warn ? MSGL_WARN : MSGL_V;
            MP_MSG(ft, level, "Matching regex %d => drop: '%s'\n", n, text);
            drop = true;
            break;
        }
    }
    talloc_free(text);
    return drop ? NULL : pkt;
}

const struct sd_filter_functions sd_filter_regex = {
    .init   = rf_init,
    .uninit = rf_uninit,
    .filter = rf_filter,
};
#endif
