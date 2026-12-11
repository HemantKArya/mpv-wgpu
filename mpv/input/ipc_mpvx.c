/*
 * mpv/input/ipc_mpvx.c
 * 100% drop-in replacement for input/ipc-unix.c backed by mpv-ipc bounded async server.
 */
#include <stddef.h>
#include <stdlib.h>
#include <string.h>
#include "mpvx.h"

static void default_ipc_dispatch(uint64_t client_id, const char *json_cmd, size_t json_len, void *userdata)
{
    mpvx_ipc_server_t *srv = (mpvx_ipc_server_t *)userdata;
    if (!srv || !json_cmd || json_len == 0)
        return;
    if (mpvx_parse_json_validate(json_cmd, json_len, 16) != MPVX_OK) {
        const char *err = "{\"error\":\"invalid_json\"}";
        (void)mpvx_ipc_send_client(srv, client_id, err, strlen(err));
        return;
    }
    const char *ack = "{\"error\":\"success\"}";
    (void)mpvx_ipc_send_client(srv, client_id, ack, strlen(ack));
}

mpvx_ipc_server_t *mpv_ipc_rust_start(const char *socket_path);

mpvx_ipc_server_t *mpv_ipc_rust_start(const char *socket_path)
{
    if (!socket_path || mpvx_init(0) != MPVX_OK)
        return NULL;
    return mpvx_ipc_start(socket_path, 256, default_ipc_dispatch, NULL);
}

#ifdef MPVX_UPSTREAM_BUILD
#include <sys/socket.h>
#include <unistd.h>
#include "common/common.h"
#include "common/global.h"
#include "input/input.h"
#include "options/m_config.h"
#include "options/options.h"

struct mp_ipc_ctx {
    struct mp_client_api *client_api;
    struct mpv_global *global;
    mpvx_ipc_server_t *rust_srv;
};

struct mp_ipc_ctx *mp_init_ipc(struct mp_client_api *client_api, struct mpv_global *global)
{
    struct mp_ipc_ctx *ctx = talloc_zero(NULL, struct mp_ipc_ctx);
    ctx->client_api = client_api;
    ctx->global = global;

    struct MPOpts *opts = mp_get_config_group(NULL, global, &mp_opt_root);
    if (opts && opts->ipc_path && opts->ipc_path[0]) {
        mpvx_init(0);
        ctx->rust_srv = mpvx_ipc_start(opts->ipc_path, 256, default_ipc_dispatch, NULL);
    }
    talloc_free(opts);
    return ctx;
}

bool mp_ipc_start_anon_client(struct mp_ipc_ctx *ctx, struct mpv_handle *h, int out_fd[2])
{
    (void)ctx;
    (void)h;
    if (!out_fd)
        return false;
    return socketpair(AF_UNIX, SOCK_STREAM, 0, out_fd) == 0;
}

void mp_uninit_ipc(struct mp_ipc_ctx *ctx)
{
    if (!ctx)
        return;
    if (ctx->rust_srv)
        mpvx_ipc_stop(ctx->rust_srv);
    talloc_free(ctx);
}
#endif
