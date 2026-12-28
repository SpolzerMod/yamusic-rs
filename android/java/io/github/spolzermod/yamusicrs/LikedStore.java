package io.github.spolzermod.yamusicrs;

import android.app.Activity;
import android.content.ContentResolver;
import android.database.Cursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.DocumentsContract;
import java.io.File;
import java.io.FileInputStream;
import java.io.InputStream;
import java.io.OutputStream;

/** Чтение и запись файлов кэша в дереве SAF без AndroidX. */
public final class LikedStore {
    private LikedStore() {}

    public static String defaultDir(Activity activity) {
        File dir = activity.getExternalFilesDir(null);
        if (dir == null) {
            dir = activity.getFilesDir();
        }
        File liked = new File(dir, "liked");
        liked.mkdirs();
        return liked.getAbsolutePath();
    }

    public static String folderLabel(String treeUri) {
        if (treeUri == null || treeUri.isEmpty()) {
            return "";
        }
        Uri tree = Uri.parse(treeUri);
        String id = DocumentsContract.getTreeDocumentId(tree);
        int colon = id.indexOf(':');
        String path = colon >= 0 ? id.substring(colon + 1) : id;
        return path.isEmpty() ? id : path;
    }

    public static boolean exists(Activity activity, String treeUri, String stem) {
        return findDocId(activity.getContentResolver(), Uri.parse(treeUri), stem) != null;
    }

    public static int openReadFd(Activity activity, String treeUri, String stem) {
        String docId = findDocId(activity.getContentResolver(), Uri.parse(treeUri), stem);
        if (docId == null) {
            return -1;
        }
        Uri tree = Uri.parse(treeUri);
        Uri doc = DocumentsContract.buildDocumentUriUsingTree(tree, docId);
        try {
            ParcelFileDescriptor pfd = activity.getContentResolver().openFileDescriptor(doc, "r");
            return pfd == null ? -1 : pfd.detachFd();
        } catch (Exception e) {
            return -1;
        }
    }

    public static boolean deleteStem(Activity activity, String treeUri, String stem) {
        ContentResolver r = activity.getContentResolver();
        Uri tree = Uri.parse(treeUri);
        boolean any = false;
        String docId;
        while ((docId = findDocId(r, tree, stem)) != null) {
            try {
                DocumentsContract.deleteDocument(r, DocumentsContract.buildDocumentUriUsingTree(tree, docId));
                any = true;
            } catch (Exception e) {
                break;
            }
        }
        return any;
    }

    /** Скопировать готовый файл в дерево под именем `name`. */
    public static boolean importFile(Activity activity, String treeUri, String name, String srcPath) {
        ContentResolver r = activity.getContentResolver();
        Uri tree = Uri.parse(treeUri);
        deleteExact(r, tree, name);
        try {
            Uri parent = DocumentsContract.buildDocumentUriUsingTree(tree, DocumentsContract.getTreeDocumentId(tree));
            Uri dest = DocumentsContract.createDocument(r, parent, "application/octet-stream", name);
            if (dest == null) {
                return false;
            }
            try (InputStream in = new FileInputStream(srcPath); OutputStream out = r.openOutputStream(dest, "w")) {
                if (out == null) {
                    return false;
                }
                byte[] buf = new byte[64 * 1024];
                int n;
                while ((n = in.read(buf)) > 0) {
                    out.write(buf, 0, n);
                }
                out.flush();
            }
            return true;
        } catch (Exception e) {
            return false;
        }
    }

    private static void deleteExact(ContentResolver r, Uri tree, String name) {
        String treeId = DocumentsContract.getTreeDocumentId(tree);
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, treeId);
        try (Cursor c = r.query(children, new String[] {
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME
        }, null, null, null)) {
            if (c == null) {
                return;
            }
            while (c.moveToNext()) {
                if (name.equals(c.getString(1))) {
                    try {
                        DocumentsContract.deleteDocument(r, DocumentsContract.buildDocumentUriUsingTree(tree, c.getString(0)));
                    } catch (Exception ignored) {
                    }
                    return;
                }
            }
        }
    }

    /** Документ `{stem}.mp3` и другие расширения кэша, без `.part`. */
    private static String findDocId(ContentResolver r, Uri tree, String stem) {
        String treeId = DocumentsContract.getTreeDocumentId(tree);
        Uri children = DocumentsContract.buildChildDocumentsUriUsingTree(tree, treeId);
        try (Cursor c = r.query(children, new String[] {
                DocumentsContract.Document.COLUMN_DOCUMENT_ID,
                DocumentsContract.Document.COLUMN_DISPLAY_NAME
        }, null, null, null)) {
            if (c == null) {
                return null;
            }
            while (c.moveToNext()) {
                String name = c.getString(1);
                if (name == null || name.endsWith(".part")) {
                    continue;
                }
                if (name.equals(stem) || name.startsWith(stem + ".")) {
                    return c.getString(0);
                }
            }
        } catch (Exception ignored) {
        }
        return null;
    }
}
