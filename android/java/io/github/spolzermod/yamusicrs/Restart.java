package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.content.Intent;
import android.os.Handler;
import android.os.Looper;

/** Перезапуск приложения после смены режима (локальный ↔ пульт). */
public final class Restart {
    private Restart() {}

    public static void restart(Activity activity) {
        Intent intent = activity.getPackageManager().getLaunchIntentForPackage(activity.getPackageName());
        if (intent == null) {
            return;
        }
        intent.addFlags(Intent.FLAG_ACTIVITY_CLEAR_TASK | Intent.FLAG_ACTIVITY_NEW_TASK);
        activity.startActivity(intent);
        activity.finishAffinity();
        // Даём системе запустить новую задачу, потом гасим старый процесс.
        new Handler(Looper.getMainLooper()).postDelayed(() -> Runtime.getRuntime().exit(0), 200);
    }
}
