#include "sc_ffi_android.h"
#include <assert.h>
#include <fcntl.h>
#include <string.h>
#include <unistd.h>
int main(int argc, char **argv) {
    assert(argc == 3 && sc_android_init(argv[1], argv[2]) && sc_android_start());
    assert(sc_android_on_screen_state_changed(false));
    assert(sc_android_on_network_changed(true));
    assert(sc_android_on_screen_state_changed(true));
    assert(sc_android_submit_text("C ABI"));
    assert(sc_android_ui_send_action("\"WindowShown\""));
    bool found = false;
    for (int i = 0; i < 12 && !found; ++i) {
        char *json = sc_android_ui_poll_patch(500);
        found = json && strstr(json, "C ABI");
        sc_android_free(json);
    }
    assert(found);
    int fds[2];
    assert(pipe(fds) == 0);
    assert(write(fds[1], "pipe", 4) == 4);
    close(fds[1]);
    assert(sc_android_submit_fd(fds[0], "application/octet-stream", "pipe.bin"));
    assert(sc_android_stop());
    return 0;
}
