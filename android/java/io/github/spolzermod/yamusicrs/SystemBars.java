package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.os.Build;
import android.util.DisplayMetrics;
import android.util.TypedValue;
import android.view.ViewConfiguration;
import android.view.WindowInsets;
import android.view.WindowInsetsController;

/** Цвет значков статус-бара и навигации поверх приложения. */
public final class SystemBars {
    private SystemBars() {}

    /** Размеры текста и параметры прокрутки для экрана песни. */
    public static float[] lyricsMetrics(Activity activity) {
        DisplayMetrics metrics = activity.getResources().getDisplayMetrics();
        float[] result = {14, 16, 20, 24, 28, 0,
                ViewConfiguration.get(activity).getScaledMaximumFlingVelocity() / metrics.density,
                ViewConfiguration.getScrollFriction()};
        // С Android 14 масштаб шрифта зависит от кегля, поэтому переводим каждый размер отдельно.
        for (int i = 0; i < 5; i++) {
            result[i] = TypedValue.applyDimension(TypedValue.COMPLEX_UNIT_SP,
                    result[i], metrics) / metrics.density;
        }
        if (Build.VERSION.SDK_INT >= 30) {
            WindowInsets insets = activity.getWindowManager().getCurrentWindowMetrics().getWindowInsets();
            // При переходе из поиска клавиатура ещё может быть видна. Её высоту в отступ не включаем.
            int mask = WindowInsets.Type.systemGestures() | WindowInsets.Type.mandatorySystemGestures()
                    | WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout()
                    | WindowInsets.Type.tappableElement();
            result[5] = insets.getInsets(mask).bottom / metrics.density;
        } else if (Build.VERSION.SDK_INT == 29) {
            WindowInsets insets = activity.getWindow().getDecorView().getRootWindowInsets();
            if (insets != null) {
                result[5] = insets.getSystemGestureInsets().bottom / metrics.density;
            }
        }
        return result;
    }

    /** Тёмные значки над светлым экраном, светлые над тёмным. */
    public static void setLight(Activity activity, boolean light) {
        // До Android 15 у панелей свой тёмный фон, светлые значки на нём видны всегда.
        if (Build.VERSION.SDK_INT < 35) {
            return;
        }
        activity.runOnUiThread(() -> {
            WindowInsetsController c = activity.getWindow().getInsetsController();
            if (c == null) {
                return;
            }
            int mask = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
            c.setSystemBarsAppearance(light ? mask : 0, mask);
        });
    }
}
