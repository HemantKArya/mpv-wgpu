#ifndef MPV_IPC_H
#define MPV_IPC_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MpvIpcServer MpvIpcServer;

typedef struct MpvIpcCallbacks {
    void *user_data;
    void *(*on_connect)(void *server_user_data, const void *waker,
                        const char *client_name, void *attach_ctx);
    char *(*on_line)(void *client_ctx, const char *line, size_t line_len);
    char *(*poll_event)(void *client_ctx, bool *out_shutdown);
    void (*on_disconnect)(void *client_ctx, bool server_shutting_down);
    void (*free_str)(char *s);
} MpvIpcCallbacks;

/* Starts a single multi-client async Tokio IPC server.
 * `listen_path` may be NULL or empty to create a server only for attached fds. */
MpvIpcServer *mpv_ipc_server_create(const char *listen_path, const MpvIpcCallbacks *cbs);

/* Attaches an already-open nonblocking-capable stream fd (takes ownership of `fd`). */
bool mpv_ipc_server_attach_fd(MpvIpcServer *srv, int32_t fd, const char *client_name, void *attach_ctx);

/* Wakes up a connected client's async task immediately so `poll_event` drains pending mpv events. */
void mpv_ipc_notify_client(const void *waker);

/* Stops accepting connections and removes the socket path before returning. */
void mpv_ipc_server_stop(MpvIpcServer *srv);

/* Stops accepting new clients, signals shutdown to active clients, and joins runtime cleanly. */
void mpv_ipc_server_destroy(MpvIpcServer *srv);

#ifdef __cplusplus
}
#endif

#endif /* MPV_IPC_H */
