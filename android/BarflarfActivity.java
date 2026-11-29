package org.barflarf.prototype;

import android.app.NativeActivity;
import android.content.ClipData;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.net.Uri;
import android.os.Bundle;
import android.os.IBinder;
import android.service.media.MediaBrowserService;
import android.util.Log;
import java.util.ArrayList;
import java.util.concurrent.atomic.AtomicReference;

public final class BarflarfActivity extends NativeActivity {
    private static final int PICK_AUDIO = 1;
    private final AtomicReference<String[]> picked = new AtomicReference<>();
    private boolean picking;
    private boolean bound;
    private final ServiceConnection playback = new ServiceConnection() {
        @Override public void onServiceConnected(ComponentName name, IBinder binder) {}
        @Override public void onServiceDisconnected(ComponentName name) {}
    };

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        bound = bindService(new Intent(this, BarflarfService.class)
                .setAction(MediaBrowserService.SERVICE_INTERFACE), playback, BIND_AUTO_CREATE);
    }

    @Override protected void onDestroy() {
        if (bound) unbindService(playback);
        super.onDestroy();
    }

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

    public String filesPath() {
        return getFilesDir().getAbsolutePath();
    }
}
