package rs.lumo.tv;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;

import java.io.File;
import java.io.FileNotFoundException;
import java.io.IOException;
import java.util.List;

/**
 * Minimalan ContentProvider bez AndroidX zavisnosti: deli isključivo preuzeti .apk fajl
 * iz foldera cache/update/ sa sistemskim instalaterom paketa.
 */
public class UpdateFileProvider extends ContentProvider {

    private static final String APK_MIME = "application/vnd.android.package-archive";

    @Override
    public boolean onCreate() {
        return true;
    }

    private File resolveApk(Uri uri) {
        Context ctx = getContext();
        if (ctx == null || uri == null) return null;
        List<String> segs = uri.getPathSegments();
        if (segs == null || segs.size() != 1) return null;
        String name = segs.get(0);
        if (name == null || name.isEmpty() || !name.endsWith(".apk")) return null;
        if (name.contains("/") || name.contains("\\") || name.contains("..")) return null;
        try {
            File dir = new File(ctx.getCacheDir(), "update").getCanonicalFile();
            File target = new File(dir, name).getCanonicalFile();
            String prefix = dir.getPath() + File.separator;
            if (!target.getPath().startsWith(prefix) || !target.isFile()) return null;
            return target;
        } catch (IOException e) {
            return null;
        }
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] selectionArgs, String sortOrder) {
        File f = resolveApk(uri);
        String[] cols = (projection != null && projection.length > 0)
            ? projection
            : new String[] { OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE };
        MatrixCursor cursor = new MatrixCursor(cols, 1);
        if (f != null) {
            Object[] row = new Object[cols.length];
            for (int i = 0; i < cols.length; i++) {
                if (OpenableColumns.DISPLAY_NAME.equals(cols[i])) {
                    row[i] = f.getName();
                } else if (OpenableColumns.SIZE.equals(cols[i])) {
                    row[i] = f.length();
                }
            }
            cursor.addRow(row);
        }
        return cursor;
    }

    @Override
    public String getType(Uri uri) {
        return APK_MIME;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        if (mode == null || !mode.startsWith("r") || mode.contains("w")) {
            throw new SecurityException("Read-only access allowed.");
        }
        File f = resolveApk(uri);
        if (f == null) {
            throw new FileNotFoundException("Update APK file not found.");
        }
        return ParcelFileDescriptor.open(f, ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public Uri insert(Uri uri, ContentValues values) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int delete(Uri uri, String selection, String[] selectionArgs) {
        throw new UnsupportedOperationException();
    }

    @Override
    public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) {
        throw new UnsupportedOperationException();
    }
}
