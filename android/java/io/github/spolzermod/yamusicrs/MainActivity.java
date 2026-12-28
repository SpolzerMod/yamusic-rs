package io.github.spolzermod.yamusicrs;

import android.app.NativeActivity;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;

/** NativeActivity с ответом системного выбора папки для кэша любимых треков. */
public class MainActivity extends NativeActivity {
    private static final int REQ_TREE = 71;
    private static MainActivity instance;
    private static String pickedUri;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        instance = this;
    }

    @Override
    protected void onDestroy() {
        if (instance == this) {
            instance = null;
        }
        super.onDestroy();
    }

    /** Открыть диалог выбора папки. Результат забирает {@link #takePickedFolder()}. */
    public static void pickFolder() {
        MainActivity a = instance;
        if (a == null) {
            return;
        }
        a.runOnUiThread(() -> {
            Intent i = new Intent(Intent.ACTION_OPEN_DOCUMENT_TREE);
            i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                    | Intent.FLAG_GRANT_WRITE_URI_PERMISSION
                    | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION
                    | Intent.FLAG_GRANT_PREFIX_URI_PERMISSION);
            a.startActivityForResult(i, REQ_TREE);
        });
    }

    /** URI выбранной папки или пустая строка, если диалог ещё не закрыли. */
    public static synchronized String takePickedFolder() {
        String uri = pickedUri;
        pickedUri = null;
        return uri == null ? "" : uri;
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != REQ_TREE || resultCode != RESULT_OK || data == null || data.getData() == null) {
            return;
        }
        Uri uri = data.getData();
        int flags = data.getFlags() & (Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_GRANT_WRITE_URI_PERMISSION);
        try {
            getContentResolver().takePersistableUriPermission(uri, flags);
        } catch (SecurityException ignored) {
        }
        synchronized (MainActivity.class) {
            pickedUri = uri.toString();
        }
    }
}
