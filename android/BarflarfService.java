package org.barflarf.prototype;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.ContentResolver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;
import android.media.MediaDescription;
import android.media.MediaMetadata;
import android.media.browse.MediaBrowser.MediaItem;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.Process;
import android.os.SystemClock;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.service.media.MediaBrowserService;
import android.util.Base64;
import android.util.Log;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.List;

public final class BarflarfService extends MediaBrowserService {
    static { System.loadLibrary("barflarf"); }

    private static final String ROOT = "root";
    private static final String PLAYLIST = "playlist";
    private static final String CHANNEL = "playback";
    private static final int NOTIFICATION = 1;
    private static final long BASE_ACTIONS = PlaybackState.ACTION_PLAY | PlaybackState.ACTION_PAUSE
            | PlaybackState.ACTION_PLAY_PAUSE | PlaybackState.ACTION_STOP
            | PlaybackState.ACTION_PLAY_FROM_MEDIA_ID | PlaybackState.ACTION_PLAY_FROM_SEARCH;
    private final Handler main = new Handler(Looper.getMainLooper());
    private List<MediaItem> catalog = Collections.emptyList();
    private MediaSession session;
    private String artworkUri;
    private PendingIntent openPlayer;
    private AudioManager audio;
    private AudioFocusRequest focus;
    private boolean foreground;
    private boolean destroyed;
    private final BroadcastReceiver unplugged = new BroadcastReceiver() {
        @Override public void onReceive(Context context, Intent intent) {
            nativeCommand("pause", 0, null);
        }
    };

    private native boolean nativeCreate();
    private native void nativeDestroy();
    private native void nativeCommand(String action, long value, String query);

    @Override public void onCreate() {
        super.onCreate();
        artworkUri = new Uri.Builder().scheme(ContentResolver.SCHEME_ANDROID_RESOURCE)
                .authority(getPackageName()).appendPath("drawable").appendPath("barflarf_artwork")
                .build().toString();
        audio = getSystemService(AudioManager.class);
        AudioAttributes attributes = new AudioAttributes.Builder()
                .setUsage(AudioAttributes.USAGE_MEDIA)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build();
        // Request callbacks instead of automatic ducking so the AAudio player can
        // apply attenuation itself, including when a stream opens during a prompt.
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                .setAudioAttributes(attributes).setWillPauseWhenDucked(true)
                .setOnAudioFocusChangeListener(change -> {
                    switch (change) {
                        case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK:
                            nativeCommand("duck", 1, null);
                            break;
                        case AudioManager.AUDIOFOCUS_GAIN:
                            nativeCommand("duck", 0, null);
                            break;
                        case AudioManager.AUDIOFOCUS_LOSS_TRANSIENT:
                        case AudioManager.AUDIOFOCUS_LOSS:
                            nativeCommand("pause", 0, null);
                            break;
                    }
                }, main).build();
        openPlayer = PendingIntent.getActivity(this, 0,
                new Intent(this, BarflarfActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP),
                PendingIntent.FLAG_IMMUTABLE);
        session = new MediaSession(this, "Barflarf");
        session.setSessionActivity(openPlayer);
        session.setPlaybackToLocal(attributes);
        session.setCallback(new MediaSession.Callback() {
            @Override public void onPlay() { nativeCommand("play", 0, null); }
            @Override public void onPause() { nativeCommand("pause", 0, null); }
            @Override public void onStop() { nativeCommand("stop", 0, null); }
            @Override public void onSkipToNext() { nativeCommand("next", 0, null); }
            @Override public void onSkipToPrevious() { nativeCommand("previous", 0, null); }
            @Override public void onSeekTo(long ms) { nativeCommand("seek", ms, null); }
            @Override public void onPlayFromMediaId(String id, Bundle extras) {
                for (MediaItem item : catalog) {
                    if (item.getMediaId().equals(id)) {
                        nativeCommand("play", Long.parseLong(id), null);
                        return;
                    }
                }
            }
            @Override public void onPlayFromSearch(String query, Bundle extras) {
                String title = extras == null ? null : extras.getString(MediaStore.EXTRA_MEDIA_TITLE);
                nativeCommand("search", 0, title != null && !title.isEmpty() ? title : query == null ? "" : query);
            }
        }, main);
        session.setPlaybackState(new PlaybackState.Builder().setActions(BASE_ACTIONS)
                .setState(PlaybackState.STATE_STOPPED, 0, 0).build());
        setSessionToken(session.getSessionToken());
        session.setActive(true);
        getSystemService(NotificationManager.class).createNotificationChannel(
                new NotificationChannel(CHANNEL, "Playback", NotificationManager.IMPORTANCE_LOW));
        if (!nativeCreate()) {
            publishState(PlaybackState.STATE_ERROR, 0, "", 0, 0, false, false,
                    "Could not initialize the audio service");
        }
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        return START_NOT_STICKY;
    }

    @Override public void onDestroy() {
        synchronized (this) {
            endPlayback();
            destroyed = true;
        }
        nativeDestroy();
        session.release();
        super.onDestroy();
    }

    @Override public BrowserRoot onGetRoot(String client, int uid, Bundle hints) {
        if (uid == Process.myUid() || uid == Process.SYSTEM_UID) return new BrowserRoot(ROOT, null);
        try {
            // MediaBrowserService validates the package/UID pair before calling us.
            // The preinstalled Android Auto and Google Assistant apps retain these flags when updated.
            ApplicationInfo info = getPackageManager().getApplicationInfo(client, 0);
            if ((info.flags & (ApplicationInfo.FLAG_SYSTEM | ApplicationInfo.FLAG_UPDATED_SYSTEM_APP)) != 0) {
                return new BrowserRoot(ROOT, null);
            }
        } catch (PackageManager.NameNotFoundException ignored) {
            return null;
        }
        if (Build.VERSION.SDK_INT >= 28) {
            // Production signing certificates published in Android's UAMP sample.
            String digest = null;
            if ("com.google.android.projection.gearhead".equals(client)) {
                digest = "/bAMQ9vei1HLMSqoHTtfoXcTrblLKPWY13+OuJ2s7t8=";
            } else if ("com.google.android.googlequicksearchbox".equals(client)) {
                digest = "8P1sW0EPJcslw7UzRsiXL64w+O50Ed+RBICtay1g24M=";
            }
            if (digest != null && getPackageManager().hasSigningCertificate(client,
                    Base64.decode(digest, Base64.NO_WRAP), PackageManager.CERT_INPUT_SHA256)) {
                return new BrowserRoot(ROOT, null);
            }
        }
        return null;
    }

    @Override public void onLoadChildren(String parent, Result<List<MediaItem>> result) {
        if (ROOT.equals(parent)) {
            result.sendResult(Collections.singletonList(new MediaItem(new MediaDescription.Builder()
                    .setMediaId(PLAYLIST).setTitle("Playlist").build(), MediaItem.FLAG_BROWSABLE)));
        } else {
            result.sendResult(PLAYLIST.equals(parent) ? catalog : Collections.emptyList());
        }
    }

    // Called by the Rust playback thread before it opens audio. Android 15 requires a
    // foreground service or a visible activity in order to grant audio focus.
    public synchronized boolean beginPlayback() {
        if (destroyed) return false;
        try {
            startForegroundService(new Intent(this, BarflarfService.class));
            startForeground(NOTIFICATION, notification("Opening audio…"));
            if (audio.requestAudioFocus(focus) == AudioManager.AUDIOFOCUS_REQUEST_GRANTED) {
                registerReceiver(unplugged, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
                foreground = true;
                return true;
            }
        } catch (RuntimeException error) {
            Log.w("Barflarf", "Could not start foreground playback", error);
        }
        audio.abandonAudioFocusRequest(focus);
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
        return false;
    }

    public synchronized void endPlayback() {
        if (!foreground) return;
        foreground = false;
        unregisterReceiver(unplugged);
        audio.abandonAudioFocusRequest(focus);
        stopForeground(STOP_FOREGROUND_REMOVE);
        stopSelf();
    }

    public void publishCatalog(long[] ids, String[] titles) {
        main.post(() -> {
            if (destroyed) return;
            List<MediaItem> items = new ArrayList<>(ids.length);
            for (int i = 0; i < ids.length; i++) {
                items.add(new MediaItem(new MediaDescription.Builder().setMediaId(Long.toString(ids[i]))
                        .setTitle(titles[i]).build(), MediaItem.FLAG_PLAYABLE));
            }
            catalog = items;
            notifyChildrenChanged(PLAYLIST);
        });
    }

    public void publishState(int state, long id, String title, long duration, long position,
            boolean previous, boolean next, String error) {
        long updated = SystemClock.elapsedRealtime();
        main.post(() -> {
            if (destroyed) return;
            long actions = BASE_ACTIONS;
            if (previous || duration > 0) actions |= PlaybackState.ACTION_SKIP_TO_PREVIOUS;
            if (next) actions |= PlaybackState.ACTION_SKIP_TO_NEXT;
            if (duration > 0 && (state == PlaybackState.STATE_PLAYING || state == PlaybackState.STATE_PAUSED)) {
                actions |= PlaybackState.ACTION_SEEK_TO;
            }
            session.setMetadata(id == 0 ? null : new MediaMetadata.Builder()
                    .putString(MediaMetadata.METADATA_KEY_MEDIA_ID, Long.toString(id))
                    .putString(MediaMetadata.METADATA_KEY_TITLE, title)
                    .putString(MediaMetadata.METADATA_KEY_ALBUM_ART_URI, artworkUri)
                    .putLong(MediaMetadata.METADATA_KEY_DURATION, duration).build());
            PlaybackState.Builder playback = new PlaybackState.Builder().setActions(actions)
                    .setState(state, position, state == PlaybackState.STATE_PLAYING ? 1f : 0f, updated);
            if (!error.isEmpty()) playback.setErrorMessage(error);
            session.setPlaybackState(playback.build());
            synchronized (this) {
                if (foreground) getSystemService(NotificationManager.class).notify(NOTIFICATION,
                        notification(title.isEmpty() ? "Opening audio…" : title));
            }
        });
    }

    private Notification notification(String title) {
        return new Notification.Builder(this, CHANNEL)
                .setSmallIcon(android.R.drawable.ic_media_play)
                .setContentTitle(title).setContentIntent(openPlayer)
                .setStyle(new Notification.MediaStyle().setMediaSession(session.getSessionToken()))
                .setOnlyAlertOnce(true).build();
    }

    public String filesPath() { return getFilesDir().getAbsolutePath(); }
    public String cachePath() { return getCacheDir().getAbsolutePath(); }

    public String documentName(String reference) {
        try (Cursor cursor = getContentResolver().query(Uri.parse(reference),
                new String[] {OpenableColumns.DISPLAY_NAME}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst()) return cursor.getString(0);
        } catch (RuntimeException error) {
            Log.w("Barflarf", "Could not read the document name", error);
        }
        return null;
    }

    public int openAudio(String reference) throws IOException {
        try (ParcelFileDescriptor descriptor = getContentResolver()
                .openFileDescriptor(Uri.parse(reference), "r")) {
            if (descriptor == null) throw new IOException("No document descriptor returned");
            return descriptor.detachFd();
        }
    }
}
