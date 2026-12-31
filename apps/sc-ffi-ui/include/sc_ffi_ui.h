#ifndef SC_FFI_UI_H
#define SC_FFI_UI_H
#include <stdbool.h>
#include <stdint.h>
#ifdef __cplusplus
extern "C" {
#endif

typedef struct ScUi ScUi;
/* UTF-8, NUL terminated. NULL home selects SC_HOME or the platform default.
   TTL is in seconds and capped at 30. One receiver per session. */
ScUi *sc_ui_create(const char *home, uint32_t ttl_seconds);
bool sc_ui_send(const ScUi *ui, const char *action_json);
bool sc_ui_activate(const ScUi *ui, const uint8_t item_id[32], bool plain_text_only);
/* timeout_ms = 0 polls. NULL means timeout or closed. Free every returned
   UTF-8 JSON string exactly once, even after the session has been destroyed. */
char *sc_ui_poll(const ScUi *ui, uint32_t timeout_ms);
/* Blocking, independent of ScUi. Pass a UTF-8 IpcRequest JSON value.
   The result is {"response":...,"qr":...} or {"error":"..."}.
   Use sc_ui_free for every result, including errors. */
char *sc_ui_control(const char *home, const char *request_json);
void sc_ui_free(char *json);
/* Stop sending and join the receiver before destroying. NULL is accepted. */
void sc_ui_destroy(ScUi *ui);

#ifdef __cplusplus
}
#endif
#endif
