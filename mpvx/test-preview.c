#include <assert.h>
#include <stdio.h>
#include <string.h>
#include "preview.h"

int main(int argc, char **argv)
{
    assert(argc == 2);
    mpvx_preview p = {0};
    int rc = mpvx_preview_open(&p, NULL, argv[1]);
    if (rc < 0)
        fprintf(stderr, "open failed %s\n", mpv_error_string(rc));
    assert(rc >= 0);
    char *stats = mpv_get_property_string(p.player, "mpvx-net-stats");
    assert(stats && strstr(stats, "http-version"));
    if (!strncmp(argv[1], "http:", 5))
        assert(strstr(stats, "\"active\":true") && strstr(stats, "\"http-version\":10"));
    mpv_free(stats);
    unsigned last = 0;
    for (int i = 0; i < 12; i++) {
        assert(mpvx_preview_get(&p, i % 3) >= 0);
        mpv_node_list *map = p.image.u.list;
        int valid = 0;
        for (int j = 0; j < map->num; j++) {
            if (!strcmp(map->keys[j], "data")) {
                size_t size = map->values[j].u.ba->size;
                assert(size && size <= 256 * 144 * 4);
                unsigned hash = 0;
                unsigned char *pixels = map->values[j].u.ba->data;
                for (size_t k = 0; k < size; k++)
                    hash = 31 * hash + pixels[k];
                assert(hash != last);
                last = hash;
                valid++;
            }
        }
        assert(valid && mpvx_preview_get(&p, i % 3 + 0.1) == 0);
        assert(map == p.image.u.list);
    }
    mpvx_preview_close(&p);
}
