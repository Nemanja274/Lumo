package rs.lumo.tv;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;

/**
 * Drži proces živim dok eksterni plejer (VLC, Just Player…) pušta torrent preko lokalnog servera.
 * Bez ovoga Android na uređaju sa 1 GB RAM-a ubija Lumo (a sa njim i server) usred filma.
 * Sam se gasi kad plejer duže vreme ništa ne čita.
 */
public class TorrentService extends Service {

    private static final String CHANNEL_ID = "torrent";
    private static final int NOTIFICATION_ID = 7;
    private static final long IDLE_STOP_MS = 10 * 60_000L;

    static {
        // već učitana iz LumoActivity (isti proces); ovde za svaki slučaj
        System.loadLibrary("lumo_app");
    }

    /** Da li lokalni torrent server ništa nije poslao poslednjih `ms` milisekundi (Rust). */
    static native boolean nativeIdleFor(long ms);

    private final Handler handler = new Handler(Looper.getMainLooper());

    private final Runnable idleCheck = new Runnable() {
        @Override
        public void run() {
            if (nativeIdleFor(IDLE_STOP_MS)) {
                stopSelf();
                return;
            }
            handler.postDelayed(this, 60_000);
        }
    };

    static void start(Context c) {
        try {
            c.startForegroundService(new Intent(c, TorrentService.class));
        } catch (Exception ignored) {
            // npr. ograničenje pokretanja iz pozadine: reprodukcija i dalje radi, samo bez zaštite
        }
    }

    static void stop(Context c) {
        try {
            c.stopService(new Intent(c, TorrentService.class));
        } catch (Exception ignored) {
        }
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm != null) {
            nm.createNotificationChannel(new NotificationChannel(CHANNEL_ID, "Torrent", NotificationManager.IMPORTANCE_LOW));
        }
        Notification n = new Notification.Builder(this, CHANNEL_ID)
            .setSmallIcon(android.R.drawable.stat_sys_download)
            .setContentTitle("Lumo")
            .setContentText(getString(R.string.torrent_external_playing))
            .setOngoing(true)
            .build();
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(NOTIFICATION_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK);
        } else {
            startForeground(NOTIFICATION_ID, n);
        }
        handler.removeCallbacks(idleCheck);
        handler.postDelayed(idleCheck, 60_000);
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        handler.removeCallbacksAndMessages(null);
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
