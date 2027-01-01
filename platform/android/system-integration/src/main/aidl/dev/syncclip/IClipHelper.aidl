package dev.syncclip;
import dev.syncclip.IClipCallback;

interface IClipHelper {
    void destroy() = 16777114;
    boolean listen(int appUid, String packageName, boolean images, boolean files, IClipCallback callback) = 1;
    boolean writeText(String text, boolean sensitive) = 2;
}
