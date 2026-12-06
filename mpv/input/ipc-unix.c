/*
 * This file is part of mpv.
 */

#include <errno.h>
#include <fcntl.h>
#include <limits.h>
#include <signal.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

#include <sys/socket.h>

#include "osdep/io.h"

#include "mpv_ipc.h"

#include "common/common.h"
#include "common/global.h"
#include "common/msg.h"
#include "input/input.h"
#include "mpv/client.h"
#include "options/m_config.h"
#include "options/options.h"
#include "options/path.h"
#include "player/client.h"

struct mp_ipc_ctx {
    struct mp_log *log;
    struct mp_client_api *client_api;
    const char *path;
    MpvIpcServer *srv;
};

struct anon_attach {
    struct mpv_handle *h;
    bool quit_on_close;
};

struct ipc_client_ctx {
    struct mp_log *log;
    struct mpv_handle *client;
    MpvIpcServer *srv;
    uint64_t client_id;
    bool quit_on_close;
};

static void ipc_wakeup_cb(void *d)
{
    struct ipc_client_ctx *cc = d;
    if (cc && cc->srv)
        mpv_ipc_notify_client(cc->srv, cc->client_id);
}

static void *ipc_on_connect(void *server_user_data, uint64_t client_id,
                            const char *client_name, void *attach_ctx)
{
    struct mp_ipc_ctx *master = server_user_data;
    struct anon_attach *att = attach_ctx;

    struct ipc_client_ctx *cc = calloc(1, sizeof(*cc));
    if (!cc) {
        free(att);
        return NULL;
    }

    cc->srv = master->srv;
    cc->client_id = client_id;

    if (att) {
        cc->client = att->h;
        cc->quit_on_close = att->quit_on_close;
        free(att);
    }

    if (!cc->client)
        cc->client = mp_new_client(master->client_api, client_name ? client_name : "ipc");

    if (!cc->client) {
        free(cc);
        return NULL;
    }

    cc->log = mp_client_get_log(cc->client);
    mpv_set_wakeup_callback(cc->client, ipc_wakeup_cb, cc);
    MP_VERBOSE(cc, "Client connected\n");
    return cc;
}

static char *ipc_on_line(void *client_ctx, const char *line, size_t line_len)
{
    struct ipc_client_ctx *cc = client_ctx;
    if (!cc || !cc->client || !line)
        return NULL;

    // mp_ipc_consume_next_command mutates the bstr buffer when advancing past line
    bstr buf = { talloc_memdup(NULL, (void *)line, line_len), (int)line_len };
    char *reply = mp_ipc_consume_next_command(cc->client, NULL, &buf);
    talloc_free(buf.start);
    if (!reply)
        return NULL;

    char *out = strdup(reply);
    talloc_free(reply);
    return out;
}

static char *ipc_poll_event(void *client_ctx, bool *out_shutdown)
{
    struct ipc_client_ctx *cc = client_ctx;
    if (!cc || !cc->client) {
        if (out_shutdown)
            *out_shutdown = true;
        return NULL;
    }

    mpv_event *event = mpv_wait_event(cc->client, 0);
    if (!event || event->event_id == MPV_EVENT_NONE)
        return NULL;

    if (event->event_id == MPV_EVENT_SHUTDOWN) {
        if (out_shutdown)
            *out_shutdown = true;
        return NULL;
    }

    char *event_msg = mp_json_encode_event(event);
    if (!event_msg)
        return NULL;

    char *out = strdup(event_msg);
    talloc_free(event_msg);
    return out;
}

static void ipc_on_disconnect(void *client_ctx, bool server_shutting_down)
{
    struct ipc_client_ctx *cc = client_ctx;
    if (!cc)
        return;

    MP_VERBOSE(cc, "Client disconnected\n");
    struct mpv_handle *h = cc->client;
    bool quit = cc->quit_on_close && !server_shutting_down;
    cc->client = NULL;
    cc->srv = NULL;
    if (h) {
        mpv_set_wakeup_callback(h, NULL, NULL);
        if (quit) {
            mpv_terminate_destroy(h);
        } else {
            mpv_destroy(h);
        }
    }
    free(cc);
}

static void ipc_free_str(char *s)
{
    free(s);
}

bool mp_ipc_start_anon_client(struct mp_ipc_ctx *ctx, struct mpv_handle *h,
                              int out_fd[2])
{
    if (!ctx || !ctx->srv)
        return false;

    int pair[2];
#ifdef SOCK_CLOEXEC
    if (socketpair(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0, pair))
        return false;
#else
    if (socketpair(AF_UNIX, SOCK_STREAM, 0, pair))
        return false;
    mp_set_cloexec(pair[0]);
    mp_set_cloexec(pair[1]);
#endif

    struct anon_attach *att = calloc(1, sizeof(*att));
    if (!att) {
        close(pair[0]);
        close(pair[1]);
        return false;
    }
    att->h = h;
    att->quit_on_close = false;

    if (!mpv_ipc_server_attach_fd(ctx->srv, pair[1], mpv_client_name(h), att)) {
        free(att);
        close(pair[0]);
        close(pair[1]);
        return false;
    }

    out_fd[0] = pair[0];
    out_fd[1] = -1;
    return true;
}

struct mp_ipc_ctx *mp_init_ipc(struct mp_client_api *client_api,
                               struct mpv_global *global)
{
    struct sigaction sa = { .sa_handler = SIG_IGN, .sa_flags = SA_RESTART };
    sigfillset(&sa.sa_mask);
    sigaction(SIGPIPE, &sa, NULL);

    struct MPOpts *opts = mp_get_config_group(NULL, global, &mp_opt_root);

    struct mp_ipc_ctx *arg = talloc_zero(NULL, struct mp_ipc_ctx);
    arg->log = mp_log_new(arg, global->log, "ipc");
    arg->client_api = client_api;
    arg->path = mp_get_user_path(arg, global, opts->ipc_path);

    MpvIpcCallbacks cbs = {
        .user_data = arg,
        .on_connect = ipc_on_connect,
        .on_line = ipc_on_line,
        .poll_event = ipc_poll_event,
        .on_disconnect = ipc_on_disconnect,
        .free_str = ipc_free_str,
    };

    const char *listen = (arg->path && arg->path[0]) ? arg->path : NULL;
    arg->srv = mpv_ipc_server_create(listen, &cbs);
    if (!arg->srv) {
        if (listen)
            MP_ERR(arg, "Could not start Rust async IPC server on '%s'\n", listen);
        talloc_free(opts);
        talloc_free(arg);
        return NULL;
    }
    if (listen)
        MP_VERBOSE(arg, "Listening to async IPC socket '%s'.\n", listen);

    if (opts->ipc_client && opts->ipc_client[0]) {
        int fd = -1;
        bstr str = bstr0(opts->ipc_client);
        if (bstr_eatstart0(&str, "fd://") && str.len) {
            long long ll = bstrtoll(str, &str, 0);
            if (!str.len && ll >= 0 && ll <= INT_MAX)
                fd = (int)ll;
        }
        if (fd < 0) {
            MP_ERR(arg, "Invalid IPC client argument: '%s'\n", opts->ipc_client);
        } else {
#ifdef F_DUPFD_CLOEXEC
            int dup_fd = fcntl(fd, F_DUPFD_CLOEXEC, 3);
#else
            int dup_fd = dup(fd);
            if (dup_fd >= 0)
                mp_set_cloexec(dup_fd);
#endif
            if (dup_fd >= 0) {
                struct anon_attach *att = calloc(1, sizeof(*att));
                if (att) {
                    att->h = NULL;
                    att->quit_on_close = true;
                    if (!mpv_ipc_server_attach_fd(arg->srv, dup_fd, "ipc", att)) {
                        free(att);
                        close(dup_fd);
                    }
                } else {
                    close(dup_fd);
                }
            }
        }
    }

    talloc_free(opts);
    return arg;
}

void mp_uninit_ipc(struct mp_ipc_ctx *arg)
{
    if (!arg)
        return;

    if (arg->srv) {
        mpv_ipc_server_destroy(arg->srv);
        arg->srv = NULL;
    }
    talloc_free(arg);
}
