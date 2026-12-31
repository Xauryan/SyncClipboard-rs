package dev.syncclip;
import java.nio.file.*;
public final class Native {
    static native boolean init(String home, String uri);
    static native boolean start();
    static native boolean stop();
    static native boolean onNetworkChanged(boolean online);
    static native boolean onScreenStateChanged(boolean on);
    static native boolean submitText(String text);
    static native boolean submitFd(int fd, String mime, String filename);
    static native boolean exportBlobToPath(String item, String path);
    static native boolean uiSendAction(String action);
    static native String uiPollPatch(int ms);
    static native String pullText();
    static native String waitText();

    public static void main(String[] args) throws Exception {
        System.loadLibrary("sc_ffi_android");
        assert init(args[0],args[1]) && start();
        assert onNetworkChanged(true) && onScreenStateChanged(true);
        assert uiSendAction("\"WindowShown\"");
        assert submitText("JNI 中文 📋");
        boolean found = false;
        for (int i=0;i<24 && !found;i++) {
            String patch=uiPollPatch(500);
            found=patch!=null && patch.contains("JNI 中文 📋");
        }
        assert found;
        // The test launcher lends the descriptor once, relinquishing ownership.
        assert submitFd(7,"application/octet-stream","jni.dat");
        Path out=Path.of(args[0],"export");
        for (int i=0;i<100;i++) {
            if (exportBlobToPath("",out.toString()) && Files.readString(out).equals("jni bytes")) break;
            Files.deleteIfExists(out);
            Thread.sleep(50);
        }
        assert Files.readString(out).equals("jni bytes");
        assert stop();
    }
}
