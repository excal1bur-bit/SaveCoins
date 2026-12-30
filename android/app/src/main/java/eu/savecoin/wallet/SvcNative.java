package eu.savecoin.wallet;

/** JNI bridge to the embedded Rust node packaged as {@code libsavecoins.so}. */
public final class SvcNative {
    static {
        System.loadLibrary("savecoins");
    }

    private SvcNative() {}

    /** Returns {"ok":true} or {"ok":false,"error":"..."}. */
    public static native String start(String dataDir, String rpcToken);

    public static native void stop();
}
