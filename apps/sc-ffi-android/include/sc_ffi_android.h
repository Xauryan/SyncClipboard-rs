#pragma once
#include <stdbool.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif
/* Process singleton. UTF-8 strings are borrowed for the call. Pass an empty
 * invitation for a paired installation. Call on a background thread. */
bool sc_android_init(const char *home, const char *invitation);
bool sc_android_start(void);
bool sc_android_stop(void);
bool sc_android_on_network_changed(bool available);
bool sc_android_on_screen_state_changed(bool on);
bool sc_android_submit_text(const char *text);
bool sc_android_await_pending(void);
/* Transfers a valid detached descriptor, including on failure. Never close twice. */
bool sc_android_submit_fd(int32_t raw_fd, const char *mime, const char *filename);
/* Hex local blob or history item ID, or empty for current head. Destination must not exist. */
bool sc_android_export_blob_to_path(const char *item, const char *path);
bool sc_android_notify_clipboard_changed(void);
bool sc_android_on_environment_changed(bool net_available, bool metered, bool screen_on, bool battery_saver);
bool sc_android_submit_clipboard_fd(int32_t raw_fd, const char *mime, const char *filename);
bool sc_android_submit_screenshot_fd(int32_t raw_fd, const char *mime, const char *filename);
bool sc_android_submit_otp(const char *code);
bool sc_android_export_blob_to_fd(const char *item, int32_t raw_fd);
bool sc_android_sync_once(int32_t timeout_ms);
/* Revision returns -1 on shutdown/timeout. Fetch ID 0 indicates failure.
 * Polling consumes a terminal result. Byte counts include encrypted framing. */
int64_t sc_android_wait_revision(int64_t after, int32_t timeout_ms);
int64_t sc_android_start_media_fetch(const char *item);
bool sc_android_cancel_media_fetch(int64_t job);
bool sc_android_ui_send_action(const char *json);
/* NULL on error or timeout. Free every non-NULL result exactly once. */
char *sc_android_status(void);
char *sc_android_control(const char *json);
char *sc_android_wait_remote_write(void);
char *sc_android_wait_media_fetch(int64_t job, int32_t timeout_ms);
char *sc_android_ui_poll_patch(uint32_t timeout_ms);
char *sc_android_pull_text(void);
char *sc_android_wait_text(void);
void sc_android_free(char *owned);
#ifdef __cplusplus
}
#endif
