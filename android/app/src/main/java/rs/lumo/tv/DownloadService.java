package rs.lumo.tv;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;

/**
 * Obaveštenje dok se preuzima: drži proces (i preuzimanja u Rust-u) živim kad je aplikacija u
 * pozadini. Tekst i napredak šalje Rust (najviše jednom u 2 s); sa 0 aktivnih servis se gasi.
 */
public class DownloadService extends Service {

    private static final String CHANNEL_ID = "downloads";
    private static final int NOTIFICATION_ID = 42;

    private static volatile boolean running;
    private static String title = null;
    private static String text = "";
    private static int pct = -1;
    private static int active;

    static synchronized void update(Context c, int count, String t, String x, int p) {
        active = count;
        title = t;
        text = x;
        pct = p;
        if (count <= 0) {
            if (running) {
                try {
                    c.stopService(new Intent(c, DownloadService.class));
                } catch (Exception ignored) {
                }
            }
            return;
        }
        if (!running) {
            try {
                c.startForegroundService(new Intent(c, DownloadService.class));
            } catch (Exception e) {
                // npr. pokretanje iz pozadine nije dozvoljeno: preuzimanje ide dok proces živi
            }
            return;
        }
        NotificationManager nm = c.getSystemService(NotificationManager.class);
        if (nm != null) nm.notify(NOTIFICATION_ID, build(c));
    }

    private static Notification build(Context c) {
        NotificationManager nm = c.getSystemService(NotificationManager.class);
        if (nm != null) {
            nm.createNotificationChannel(new NotificationChannel(CHANNEL_ID, c.getString(R.string.channel_downloads), NotificationManager.IMPORTANCE_LOW));
        }
        Intent open = new Intent(c, LumoActivity.class)
            .putExtra(LumoActivity.EXTRA_OPEN, "downloads")
            .addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        PendingIntent pi = PendingIntent.getActivity(c, 1, open, PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        String shownTitle = (title != null && !title.isEmpty()) ? title : c.getString(R.string.download_default_title);
        Notification.Builder b = new Notification.Builder(c, CHANNEL_ID)
            .setSmallIcon(R.drawable.ic_download)
            .setContentTitle(shownTitle)
            .setContentText(text)
            .setOngoing(true)
            .setOnlyAlertOnce(true)
            .setContentIntent(pi);
        if (pct >= 0) b.setProgress(100, pct, false);
        else b.setProgress(0, 0, true);
        return b.build();
    }

    @Override
    public void onCreate() {
        super.onCreate();
        running = true;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        Notification n = build(this);
        if (Build.VERSION.SDK_INT >= 29) {
            startForeground(NOTIFICATION_ID, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_DATA_SYNC);
        } else {
            startForeground(NOTIFICATION_ID, n);
        }
        if (active <= 0) stopSelf();
        return START_NOT_STICKY;
    }

    @Override
    public void onDestroy() {
        running = false;
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
