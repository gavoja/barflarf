package org.barflarf.prototype;

import android.app.NativeActivity;
import android.content.ClipData;
import android.content.Intent;
import android.database.Cursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import android.util.Log;
import java.io.IOException;
import java.util.ArrayList;
import java.util.concurrent.atomic.AtomicReference;

public final class BarflarfActivity extends NativeActivity {
    private static final int PICK_AUDIO = 1;
    private final AtomicReference<String[]> picked = new AtomicReference<>();
    private boolean picking;

    public void pickAudio() {
        runOnUiThread(() -> {
            if (picking) return;
            Intent intent = new Intent(Intent.ACTION_OPEN_DOCUMENT)
                    .addCategory(Intent.CATEGORY_OPENABLE)
                    .setType("audio/*")
                    .putExtra(Intent.EXTRA_ALLOW_MULTIPLE, true)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION
                            | Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION);
            try {
                startActivityForResult(intent, PICK_AUDIO);
                picking = true;
            } catch (RuntimeException error) {
                Log.w("Barflarf", "Could not open document picker", error);
                picked.set(new String[] {"Could not open the audio file picker"});
            }
        });
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode != PICK_AUDIO) return;
        picking = false;
        ArrayList<String> result = new ArrayList<>();
        if (resultCode == RESULT_OK && data != null) {
            ClipData items = data.getClipData();
            if (items == null) {
                addPicked(result, data.getData(), data.getFlags());
            } else {
                for (int i = 0; i < items.getItemCount(); i++) {
                    addPicked(result, items.getItemAt(i).getUri(), data.getFlags());
                }
            }
        }
        picked.set(result.toArray(new String[0]));
    }

    private void addPicked(ArrayList<String> result, Uri uri, int flags) {
        if (uri == null || !"content".equals(uri.getScheme())) return;
        boolean persistent = false;
        if ((flags & Intent.FLAG_GRANT_PERSISTABLE_URI_PERMISSION) != 0) {
            try {
                getContentResolver().takePersistableUriPermission(
                        uri, Intent.FLAG_GRANT_READ_URI_PERMISSION);
                persistent = true;
            } catch (SecurityException error) {
                Log.w("Barflarf", "Provider did not retain read access", error);
            }
        }
        result.add(uri.toString());
        result.add(persistent ? "1" : "0");
    }

    public String[] takePickedAudio() {
        return picked.getAndSet(null);
    }

    public String documentName(String reference) {
        try (Cursor cursor = getContentResolver().query(Uri.parse(reference),
                new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) return cursor.getString(0);
        } catch (RuntimeException error) {
            Log.w("Barflarf", "Could not read the document name", error);
        }
        return null;
    }

    public String cachePath() {
        return getCacheDir().getAbsolutePath();
    }

    public int openAudio(String reference) throws IOException {
        try (ParcelFileDescriptor descriptor = getContentResolver()
                .openFileDescriptor(Uri.parse(reference), "r")) {
            if (descriptor == null) throw new IOException("No document descriptor returned");
            return descriptor.detachFd();
        }
    }
}
