package dev.syncclip;
import dev.syncclip.IClipCallback;
interface IClipHelper {
    void destroy() = 16777114;
    boolean listen(int userId, IClipCallback callback) = 1;
    void write(String text) = 2;
}
