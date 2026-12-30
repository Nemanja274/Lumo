package rs.lumo.tv;

import android.app.Activity;
import android.app.NativeActivity;
import android.app.UiModeManager;
import android.content.ActivityNotFoundException;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.media.audiofx.DynamicsProcessing;
import android.media.audiofx.LoudnessEnhancer;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Looper;
import android.provider.Settings;
import android.util.Log;
import android.view.KeyEvent;
import android.view.View;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;

import java.io.File;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicInteger;

/**
 * Jedina aktivnost aplikacije. Ceo interfejs (Slint) i plejer (libmpv) su u Rust biblioteci
 * liblumo_app.so: NativeActivity je pokreće (android_main), a ova klasa radi samo ono što na
 * Androidu mora kroz Javu — namere, položaj ekrana, sistemske trake, servisi i tasteri za medije.
 * Statičke metode poziva Rust (preko JNI-ja), sa bilo koje niti.
 */
public class LumoActivity extends NativeActivity {

    static {
        // ista biblioteka koju učitava NativeActivity; ovde da bi native metode bile povezane
        System.loadLibrary("lumo_app");
    }

    /** Dodatak na nameri: stranica koju treba otvoriti (npr. "downloads" iz obaveštenja). */
    static final String EXTRA_OPEN = "rs.lumo.tv.OPEN";

    /** Taster za medije sa daljinskog (Slint ih ne prepoznaje). */
    static native void nativeKey(int keyCode);

    /** Otvori stranicu (dodir na obaveštenje). */
    static native void nativeOpen(String page);

    /** Oslobađanje keševa kada Android javi manjak memorije ili odlazak u pozadinu. */
    static native void nativeTrimMemory(int level);

    private static DynamicsProcessing sDynamics;
    private static LoudnessEnhancer sLoudness;

    @Override
    protected void onDestroy() {
        releaseAudioEq();
        super.onDestroy();
    }

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        handleIntent(getIntent());
    }

    @Override
    protected void onNewIntent(Intent intent) {
        super.onNewIntent(intent);
        setIntent(intent);
        handleIntent(intent);
    }

    private static void handleIntent(Intent i) {
        if (i == null) return;
        String page = i.getStringExtra(EXTRA_OPEN);
        if (page != null) {
            i.removeExtra(EXTRA_OPEN);
            nativeOpen(page);
        }
    }

    /**
     * "Nazad" na početnoj (Slint tada zatvara aktivnost): aplikacija ide u pozadinu umesto da se
     * ugasi — preuzimanja nastavljaju, a ponovno otvaranje je trenutno (kao Android 12+ za glavni
     * ekran).
     */
    @Override
    public void finish() {
        if (!moveTaskToBack(true)) super.finish();
    }

    @Override
    public void onTrimMemory(int level) {
        super.onTrimMemory(level);
        nativeTrimMemory(level);
    }

    @Override
    public void onLowMemory() {
        super.onLowMemory();
        nativeTrimMemory(80);
    }

    // ---------------------------------------------------------------------------------------------
    // tasteri: strelice, OK, nazad i meni obrađuje Slint; ovde stižu oni koje on ne obradi

    private static boolean isMediaKey(int code) {
        switch (code) {
            case KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE:
            case KeyEvent.KEYCODE_MEDIA_PLAY:
            case KeyEvent.KEYCODE_MEDIA_PAUSE:
            case KeyEvent.KEYCODE_MEDIA_FAST_FORWARD:
            case KeyEvent.KEYCODE_MEDIA_REWIND:
            case KeyEvent.KEYCODE_MEDIA_PREVIOUS:
            case KeyEvent.KEYCODE_MEDIA_NEXT:
            case KeyEvent.KEYCODE_CAPTIONS:
            case KeyEvent.KEYCODE_INFO:
            case KeyEvent.KEYCODE_PROG_RED:
            case KeyEvent.KEYCODE_PROG_GREEN:
            case KeyEvent.KEYCODE_PROG_YELLOW:
            case KeyEvent.KEYCODE_PROG_BLUE:
                return true;
            default:
                return false;
        }
    }

    @Override
    public boolean dispatchKeyEvent(KeyEvent e) {
        if (isMediaKey(e.getKeyCode())) {
            if (e.getAction() == KeyEvent.ACTION_DOWN) nativeKey(e.getKeyCode());
            return true;
        }
        // ostalo (npr. "nazad" na početnoj, jačina zvuka): podrazumevano ponašanje Androida
        return super.dispatchKeyEvent(e);
    }

    // ---------------------------------------------------------------------------------------------
    // pozivi iz Rust-a

    /** Folderi aplikacije: [files, cache, preuzimanja] (preuzimanja kao u staroj verziji). */
    public static String[] dirs(Activity a) {
        File movies = null;
        try {
            movies = a.getExternalFilesDir(Environment.DIRECTORY_MOVIES);
        } catch (Throwable ignored) {
        }
        File dl = new File(movies != null ? movies : new File(a.getFilesDir(), "Movies"), "Lumo");
        return new String[] {
            a.getFilesDir().getAbsolutePath(),
            a.getCacheDir().getAbsolutePath(),
            dl.getAbsolutePath()
        };
    }

    private interface IntAction {
        int run();
    }

    private static int runOnMainInt(final Activity a, final IntAction action, int fallback) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            try {
                return action.run();
            } catch (Throwable t) {
                Log.e("Lumo", "UI action failed", t);
                return fallback;
            }
        }
        final AtomicInteger result = new AtomicInteger(fallback);
        final CountDownLatch latch = new CountDownLatch(1);
        a.runOnUiThread(() -> {
            try {
                result.set(action.run());
            } catch (Throwable t) {
                Log.e("Lumo", "UI action failed", t);
            } finally {
                latch.countDown();
            }
        });
        try {
            latch.await(5, TimeUnit.SECONDS);
        } catch (InterruptedException ignored) {
            Thread.currentThread().interrupt();
        }
        return result.get();
    }

    /** Link u pregledaču ili aplikaciji koja ga otvara (YouTube, torrent klijent…). */
    public static boolean openUrl(final Activity a, final String url) {
        return runOnMainInt(a, () -> {
            Uri uri = Uri.parse(url);
            Intent i = new Intent(Intent.ACTION_VIEW, uri)
                .addCategory(Intent.CATEGORY_BROWSABLE)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            try {
                a.startActivity(i);
                return 1;
            } catch (ActivityNotFoundException e) {
                Intent fallback = new Intent(Intent.ACTION_VIEW, uri)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                a.startActivity(fallback);
                return 1;
            }
        }, 0) == 1;
    }

    /** Eksterni plejer (VLC, Just Player, MX…): naslov i HTTP zaglavlja kao dodaci. */
    public static boolean openVideo(final Activity a, final String url, final String title, final String[] headers) {
        return runOnMainInt(a, () -> {
            Uri uri = url.startsWith("/") ? Uri.fromFile(new File(url)) : Uri.parse(url);
            Intent i = new Intent(Intent.ACTION_VIEW)
                .setDataAndType(uri, "video/*")
                .putExtra("title", title)
                .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
            if (headers != null && headers.length > 0) i.putExtra("headers", headers);
            a.startActivity(i);
            return 1;
        }, 0) == 1;
    }

    private static boolean isTv(Context c) {
        UiModeManager m = (UiModeManager) c.getSystemService(Context.UI_MODE_SERVICE);
        if (m != null && m.getCurrentModeType() == Configuration.UI_MODE_TYPE_TELEVISION) return true;
        return c.getPackageManager().hasSystemFeature(PackageManager.FEATURE_LEANBACK);
    }

    private static boolean isPhone(Context c) {
        if (isTv(c)) return false;
        if (!c.getPackageManager().hasSystemFeature(PackageManager.FEATURE_TOUCHSCREEN)) return false;
        int sw = c.getResources().getConfiguration().smallestScreenWidthDp;
        return sw > 0 && sw < 600;
    }

    /** Plejer otvoren: telefon položeno, bez sistemskih traka. Zatvoren: kao pre. */
    public static void playerMode(final Activity a, final boolean on) {
        a.runOnUiThread(() -> {
            if (isPhone(a)) {
                a.setRequestedOrientation(on
                    ? ActivityInfo.SCREEN_ORIENTATION_SENSOR_LANDSCAPE
                    : ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED);
            }
            Window w = a.getWindow();
            if (Build.VERSION.SDK_INT >= 30) {
                WindowInsetsController c = w.getInsetsController();
                if (c == null) return;
                if (on) {
                    c.setSystemBarsBehavior(WindowInsetsController.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE);
                    c.hide(WindowInsets.Type.systemBars());
                } else {
                    // traka stanja ostaje skrivena (tema preko celog ekrana)
                    c.show(WindowInsets.Type.navigationBars());
                }
            } else {
                int f = View.SYSTEM_UI_FLAG_FULLSCREEN;
                if (on) {
                    f |= View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        | View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        | View.SYSTEM_UI_FLAG_LAYOUT_STABLE;
                }
                w.getDecorView().setSystemUiVisibility(f);
            }
        });
    }

    /** Ekran se ne gasi dok video ide. */
    public static void keepScreenOn(final Activity a, final boolean on) {
        a.runOnUiThread(() -> {
            if (on) a.getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            else a.getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        });
    }

    private static synchronized void releaseAudioEq() {
        try {
            if (sDynamics != null) {
                sDynamics.setEnabled(false);
                sDynamics.release();
                sDynamics = null;
            }
        } catch (Throwable ignored) {
            sDynamics = null;
        }
        try {
            if (sLoudness != null) {
                sLoudness.setEnabled(false);
                sLoudness.release();
                sLoudness = null;
            }
        } catch (Throwable ignored) {
            sLoudness = null;
        }
    }

    /**
     * Automatski ekvilajzer zvuka za Android: koristi DynamicsProcessing (API 28+: pojačanje tihog
     * dijaloga + MBC kompresija glasnih efekata 4.5:1 + limiter) ili LoudnessEnhancer (API 26–27).
     */
    public static synchronized void setAudioEqualizer(final Activity a, final boolean on) {
        if (!on) {
            releaseAudioEq();
            return;
        }
        if (sDynamics != null || sLoudness != null) {
            return;
        }
        try {
            if (Build.VERSION.SDK_INT >= 28) {
                DynamicsProcessing.Config cfg = new DynamicsProcessing.Config.Builder(
                    DynamicsProcessing.VARIANT_FAVOR_FREQUENCY_RESOLUTION,
                    1,
                    false, 0,
                    true, 1,
                    false, 0,
                    true
                ).build();
                DynamicsProcessing dp = new DynamicsProcessing(0, 0, cfg);
                dp.setInputGainAllChannelsTo(7.0f);
                DynamicsProcessing.Mbc mbc = new DynamicsProcessing.Mbc(true, true, 1);
                DynamicsProcessing.MbcBand band = new DynamicsProcessing.MbcBand(
                    true, 20000.0f,
                    8.0f, 180.0f, 4.5f, -18.0f, 6.0f,
                    -65.0f, 1.0f, 0.0f, 0.0f
                );
                mbc.setBand(0, band);
                dp.setMbcAllChannelsTo(mbc);
                DynamicsProcessing.Limiter lim = new DynamicsProcessing.Limiter(
                    true, true, 0, 2.0f, 50.0f, 10.0f, -1.5f, 0.0f
                );
                dp.setLimiterAllChannelsTo(lim);
                dp.setEnabled(true);
                sDynamics = dp;
                return;
            }
        } catch (Throwable t) {
            Log.w("Lumo", "DynamicsProcessing unavailable, falling back", t);
            releaseAudioEq();
        }
        try {
            LoudnessEnhancer le = new LoudnessEnhancer(0);
            le.setTargetGain(600); // +6 dB za tih govor
            le.setEnabled(true);
            sLoudness = le;
        } catch (Throwable t) {
            Log.w("Lumo", "LoudnessEnhancer unavailable", t);
            releaseAudioEq();
        }
    }

    /** Preuzimanja u toku (0 = gotovo): servis sa obaveštenjem drži proces živim. */
    public static void downloads(Activity a, int active, String title, String text, int pct) {
        DownloadService.update(a.getApplicationContext(), active, title, text, pct);
    }

    /**
     * Android 13+: obaveštenje sa napretkom preuzimanja traži dozvolu — pita se kad korisnik
     * pokrene preuzimanje (kao u staroj verziji). Bez dozvole preuzimanje i dalje radi.
     */
    public static void askNotifications(final Activity a) {
        if (Build.VERSION.SDK_INT < 33) return;
        a.runOnUiThread(() -> {
            try {
                final String perm = "android.permission.POST_NOTIFICATIONS";
                if (a.checkSelfPermission(perm) != PackageManager.PERMISSION_GRANTED) {
                    a.requestPermissions(new String[] { perm }, 41);
                }
            } catch (Exception ignored) {
            }
        });
    }

    /** Eksterni plejer pušta torrent sa lokalnog servera: proces mora da ostane živ. */
    public static void torrentService(Activity a, boolean on) {
        if (on) TorrentService.start(a.getApplicationContext());
        else TorrentService.stop(a.getApplicationContext());
    }

    /**
     * Pokreće sistemski instalater za preuzeti APK iz cache/update/.
     * Vraća: 1 = instalater pokrenut, 2 = otvorena podešavanja dozvole za nepoznate izvore, 0 = greška.
     */
    public static int installApk(final Activity a, final String path) {
        final File f = new File(path);
        if (!f.isFile()) return 0;
        return runOnMainInt(a, () -> {
            if (Build.VERSION.SDK_INT >= 26 && !a.getPackageManager().canRequestPackageInstalls()) {
                try {
                    Intent perm = new Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:" + a.getPackageName())
                    ).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                    a.startActivity(perm);
                    return 2;
                } catch (Throwable ignored) {
                    // Neki Android TV uređaji nemaju ovaj ekran podešavanja — probaj direktno instalater
                }
            }
            Uri uri = Build.VERSION.SDK_INT >= 24
                ? new Uri.Builder()
                    .scheme("content")
                    .authority(a.getPackageName() + ".update")
                    .appendPath(f.getName())
                    .build()
                : Uri.fromFile(f);
            try {
                Intent i = new Intent(Intent.ACTION_VIEW)
                    .setDataAndType(uri, "application/vnd.android.package-archive")
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
                a.startActivity(i);
                return 1;
            } catch (ActivityNotFoundException e) {
                @SuppressWarnings("deprecation")
                Intent i = new Intent(Intent.ACTION_INSTALL_PACKAGE)
                    .setData(uri)
                    .putExtra(Intent.EXTRA_NOT_UNKNOWN_SOURCE, true)
                    .addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
                a.startActivity(i);
                return 1;
            }
        }, 0);
    }
}
