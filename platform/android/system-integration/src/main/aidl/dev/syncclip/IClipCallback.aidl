package dev.syncclip;
import android.os.ParcelFileDescriptor;

// Synchronous handoff. Each side closes its own descriptor.
interface IClipCallback {
    void clipboardChanged();
    void changedText(String text);
    void changedAttachment(in ParcelFileDescriptor pfd, String mime, String displayName);
    void screenshotFile(in ParcelFileDescriptor pfd, String mime, String displayName);
    void probeRead(String marker);
    void failed(String code);
}
