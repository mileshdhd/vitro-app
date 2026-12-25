package app.vitro.mobile;

final class Bridge {
    static { System.loadLibrary("vitro_mobile"); }
    static native int connect(String target, byte[] passwordUtf8);
    // The key stays in Java. The native dial thread calls publicKey() and sign(byte[]).
    static native int connectDevice(String target, byte[] passwordUtf8, Object deviceKey, boolean enroll);
    static native int[] poll();
    static native void send(int kind, int a, int b, String text);
    static native void close();

    static void event(int kind, int a, int b) {
        send(kind, a, b, "");
    }

    static void key(int vk) {
        event(3, vk, 1);
        event(3, vk, 0);
    }
}
