package io.github.spolzermod.yamusicrs;

import android.content.Context;
import android.net.wifi.WifiManager;

/** MulticastLock: без него Android отбрасывает mDNS-пакеты (обнаружение сервера). */
public final class Multicast {
    private static WifiManager.MulticastLock lock;

    private Multicast() {}

    public static synchronized void acquire(Context context) {
        if (lock != null) {
            return;
        }
        WifiManager wifi = (WifiManager) context.getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        if (wifi == null) {
            return;
        }
        lock = wifi.createMulticastLock("yamusic-rs-mdns");
        lock.setReferenceCounted(false);
        lock.acquire();
    }

    public static synchronized void release() {
        if (lock == null) {
            return;
        }
        lock.release();
        lock = null;
    }
}
