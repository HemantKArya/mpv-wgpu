/*
 * This file is part of mpv.
 *
 * mpv is free software; you can redistribute it and/or
 * modify it under the terms of the GNU Lesser General Public
 * License as published by the Free Software Foundation; either
 * version 2.1 of the License, or (at your option) any later version.
 *
 * mpv is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU Lesser General Public License for more details.
 *
 * You should have received a copy of the GNU Lesser General Public
 * License along with mpv.  If not, see <http://www.gnu.org/licenses/>.
 */

#include <stdlib.h>
#include <string.h>
#include <math.h>
#include <inttypes.h>

#include <mpv/client.h>

#include "mpv_parse.h"

#include "common/common.h"
#include "misc/bstr.h"

#include "json.h"

void json_skip_whitespace(char **src)
{
    while (1) {
        char c = **src;
        if (c != ' ' && c != '\t' && c != '\n' && c != '\r')
            return;
        *src += 1;
    }
}

static void jv_null(void *dst)
{
    ((struct mpv_node *)dst)->format = MPV_FORMAT_NONE;
}

static void jv_bool(void *dst, bool val)
{
    struct mpv_node *n = dst;
    n->format = MPV_FORMAT_FLAG;
    n->u.flag = val ? 1 : 0;
}

static void jv_int(void *dst, int64_t val)
{
    struct mpv_node *n = dst;
    n->format = MPV_FORMAT_INT64;
    n->u.int64 = val;
}

static void jv_double(void *dst, double val)
{
    struct mpv_node *n = dst;
    n->format = MPV_FORMAT_DOUBLE;
    n->u.double_ = val;
}

static void jv_string(void *ctx, void *dst, const char *s, size_t len)
{
    struct mpv_node *n = dst;
    n->format = MPV_FORMAT_STRING;
    n->u.string = talloc_strndup(ctx, s, len);
}

static void *jv_array(void *ctx, void *dst, size_t count)
{
    struct mpv_node *n = dst;
    struct mpv_node_list *list = talloc_zero(ctx, struct mpv_node_list);
    list->num = (int)count;
    if (count > 0)
        list->values = talloc_zero_array(list, struct mpv_node, (int)count);
    n->format = MPV_FORMAT_NODE_ARRAY;
    n->u.list = list;
    return list->values;
}

static void *jv_array_item_ptr(void *items_ptr, size_t idx)
{
    return &((struct mpv_node *)items_ptr)[idx];
}

static void *jv_object(void *ctx, void *dst, size_t count)
{
    struct mpv_node *n = dst;
    struct mpv_node_list *list = talloc_zero(ctx, struct mpv_node_list);
    list->num = (int)count;
    if (count > 0) {
        list->keys = talloc_zero_array(list, char *, (int)count);
        list->values = talloc_zero_array(list, struct mpv_node, (int)count);
    }
    n->format = MPV_FORMAT_NODE_MAP;
    n->u.list = list;
    return list;
}

static void *jv_object_entry_val_ptr(void *ctx, void *kvs_ptr, size_t idx,
                                      const char *k, size_t klen)
{
    struct mpv_node_list *list = kvs_ptr;
    list->keys[idx] = talloc_strndup(list, k, klen);
    return &list->values[idx];
}

static const MpvJsonVisitor mpv_json_visitor = {
    .on_null = jv_null,
    .on_bool = jv_bool,
    .on_int = jv_int,
    .on_double = jv_double,
    .on_string = jv_string,
    .on_array = jv_array,
    .array_item_ptr = jv_array_item_ptr,
    .on_object = jv_object,
    .object_entry_val_ptr = jv_object_entry_val_ptr,
};

int json_parse(void *ta_parent, struct mpv_node *dst, char **src, int max_depth)
{
    if (!src || !*src || max_depth <= 0)
        return -1;

    size_t consumed = 0;
    size_t len = strlen(*src);
    if (!mpv_parse_json_node(*src, len, max_depth, ta_parent, dst,
                             &mpv_json_visitor, &consumed))
    {
        return -1;
    }
    *src += consumed;
    return 0;
}

#define APPEND(b, s) bstr_xappend(NULL, (b), bstr0(s))

static void write_json_str(bstr *b, const unsigned char *str)
{
    mp_assert(str);
    size_t out_len = 0;
    char *escaped = mpv_parse_json_escape(str, strlen((const char *)str), &out_len);
    if (escaped) {
        bstr_xappend(NULL, b, (bstr){escaped, out_len});
        mpv_parse_free_str(escaped);
    } else {
        APPEND(b, "\"\"");
    }
}

static void add_indent(bstr *b, int indent)
{
    if (indent < 0)
        return;
    bstr_xappend(NULL, b, bstr0("\n"));
    for (int n = 0; n < indent; n++)
        bstr_xappend(NULL, b, bstr0(" "));
}

int json_append(bstr *b, const struct mpv_node *src, int indent)
{
    switch (src->format) {
    case MPV_FORMAT_NONE:
        APPEND(b, "null");
        return 0;
    case MPV_FORMAT_FLAG:
        APPEND(b, src->u.flag ? "true" : "false");
        return 0;
    case MPV_FORMAT_INT64:
        bstr_xappend_asprintf(NULL, b, "%"PRId64, src->u.int64);
        return 0;
    case MPV_FORMAT_DOUBLE: {
        const char *px = (isfinite(src->u.double_) || indent == 0) ? "" : "\"";
        bstr_xappend_asprintf(NULL, b, "%s%f%s", px, src->u.double_, px);
        return 0;
    }
    case MPV_FORMAT_STRING:
        if (indent == 0)
            APPEND(b, src->u.string);
        else
            write_json_str(b, (const unsigned char *)src->u.string);
        return 0;
    case MPV_FORMAT_NODE_ARRAY:
    case MPV_FORMAT_NODE_MAP: {
        struct mpv_node_list *list = src->u.list;
        bool is_obj = src->format == MPV_FORMAT_NODE_MAP;
        APPEND(b, is_obj ? "{" : "[");
        int next_indent = indent >= 0 ? indent + 1 : -1;
        for (int n = 0; n < list->num; n++) {
            if (n)
                APPEND(b, ",");
            add_indent(b, next_indent);
            if (is_obj) {
                write_json_str(b, (const unsigned char *)list->keys[n]);
                APPEND(b, ":");
            }
            json_append(b, &list->values[n], next_indent);
        }
        add_indent(b, indent);
        APPEND(b, is_obj ? "}" : "]");
        return 0;
    }
    }
    return -1; // unknown format
}

static int json_append_str(char **dst, struct mpv_node *src, int indent)
{
    bstr buffer = bstr0(*dst);
    int r = json_append(&buffer, src, indent);
    *dst = buffer.start;
    return r;
}

int json_write(char **dst, struct mpv_node *src)
{
    return json_append_str(dst, src, -1);
}

int json_write_pretty(char **dst, struct mpv_node *src)
{
    return json_append_str(dst, src, 0);
}
