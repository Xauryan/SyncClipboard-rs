#include "sc_ffi_ui.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

/* The caller seeds this item and then changes Head. A matching ResetSnapshot
   is required before activation, and the IPC acknowledgement before exit. */
int main(int argc, char **argv) {
    if (argc != 2 || strlen(argv[1]) != 64) return 2;
    uint8_t id[32];
    for (size_t i = 0; i < sizeof id; ++i) {
        if (sscanf(argv[1] + 2 * i, "%2hhx", &id[i]) != 1) return 2;
    }
    ScUi *ui = sc_ui_create(NULL, 0);
    if (!ui) return 3;
    const char query[] = "{\"SetQuery\":{\"query_id\":1,\"text\":\"ffi-c-smoke\"}}";
    bool submitted = false, ok = false;
    if (sc_ui_send(ui, query)) {
        for (int n = 0; n < 40; ++n) {
            char *patch = sc_ui_poll(ui, 200);
            if (!patch) continue;
            if (!submitted && strstr(patch, "ResetSnapshot") &&
                strstr(patch, "ffi-c-smoke") && !strstr(patch, "different-head"))
                submitted = sc_ui_activate(ui, id, true);
            if (submitted && strstr(patch, "CommandResult") && strstr(patch, "\"error\":null"))
                ok = true;
            sc_ui_free(patch);
            if (ok) break;
        }
    }
    bool exited = false;
    if (ok && sc_ui_send(ui, "\"WindowHidden\"")) {
        for (int n = 0; n < 20 && !exited; ++n) {
            char *patch = sc_ui_poll(ui, 200);
            exited = patch && strcmp(patch, "\"ShouldExit\"") == 0;
            sc_ui_free(patch);
        }
    }
    char *extra = sc_ui_poll(ui, 200);
    bool once = exited && !extra;
    sc_ui_free(extra);
    sc_ui_destroy(ui);
    return once ? EXIT_SUCCESS : EXIT_FAILURE;
}
