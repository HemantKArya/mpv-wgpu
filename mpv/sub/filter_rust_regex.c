#include <string.h>

#include "config.h"
#include "mpv_parse.h"

#include "common/common.h"
#include "common/msg.h"
#include "misc/bstr.h"
#include "options/options.h"
#include "sd.h"

struct priv {
    int offset;
    MpvRegexSet *set;
};

static bool rf_init(struct sd_filter *ft)
{
    if (strcmp(ft->codec, "ass") != 0)
        return false;

    char **items = ft->opts->rust_rf_items;
#if !HAVE_POSIX
    if (!items)
        items = ft->opts->rf_items;
#endif
    if (!ft->opts->rf_enable || !items || !items[0])
        return false;

    size_t count = 0;
    while (items[count])
        count++;

    struct priv *p = talloc_zero(ft, struct priv);
    ft->priv = p;

    p->set = mpv_parse_regex_create((const char *const *)items, count);
    if (!p->set) {
        MP_ERR(ft, "Failed compiling subtitle filter regular expression(s).\n");
        return false;
    }

    p->offset = sd_ass_fmt_offset(ft->event_format);
    return true;
}

static void rf_uninit(struct sd_filter *ft)
{
    struct priv *p = ft->priv;
    if (p && p->set) {
        mpv_parse_regex_destroy(p->set);
        p->set = NULL;
    }
}

static struct demux_packet *rf_filter(struct sd_filter *ft,
                                      struct demux_packet *pkt)
{
    struct priv *p = ft->priv;
    char *text = bstrto0(NULL, sd_ass_pkt_text(ft, pkt, p->offset));
    bool drop = false;

    if (ft->opts->rf_plain)
        sd_ass_to_plaintext(&text, text);

    int32_t matched = mpv_parse_regex_first_match(p->set, text, strlen(text));
    if (matched >= 0) {
        int level = ft->opts->rf_warn ? MSGL_WARN : MSGL_V;
        MP_MSG(ft, level, "Matching regex %d => drop: '%s'\n", matched, text);
        drop = true;
    }

    talloc_free(text);
    return drop ? NULL : pkt;
}

const struct sd_filter_functions sd_filter_rust_regex = {
    .init   = rf_init,
    .uninit = rf_uninit,
    .filter = rf_filter,
};
