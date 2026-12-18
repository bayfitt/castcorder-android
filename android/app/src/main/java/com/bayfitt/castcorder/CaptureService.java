package com.bayfitt.castcorder;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.ServiceInfo;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.ResultReceiver;

import java.lang.ref.WeakReference;
import java.util.Collections;
import java.util.HashSet;
import java.util.Set;

/** Lets an explicitly started capture keep its camera and mic permissions in the background. */
public final class CaptureService extends Service {
    static final String REPLY = "capture_reply";
    static final String ACTION_RECORD_SOLO = "com.bayfitt.castcorder.action.RECORD_SOLO";
    static final String SOLO_NAME = "capture_name";
    static final String SOLO_VIDEO_CODEC = "capture_video_codec";
    static final String SOLO_VIDEO_BITRATE_BPS = "capture_video_bitrate_bps";
    static final String SOLO_FPS = "capture_fps";
    static final String SOLO_CAMERA_ID = "capture_camera_id";
    static final String SOLO_MICROPHONE_ID = "capture_microphone_id";
    static final String SOLO_ZOOM = "capture_zoom_ratio";
    static final String SOLO_EXPOSURE = "capture_exposure_index";
    static final String SOLO_PREFERENCES = "castcorder-native-recordings";
    static final String SOLO_DOWNLOAD_IDS = "downloads";
    static final int READY = 1;
    static final int FAILED = 2;
    static final int STOP_REQUESTED = 3;
    static final String ACTION_STOP = "com.bayfitt.castcorder.action.STOP_CAPTURE";
    private static final String CHANNEL = "castcorder-capture";
    private static final int NOTIFICATION = 2702;

    private static WeakReference<MainActivity> activity = new WeakReference<>(null);
    private static volatile String soloState = "idle";
    private static CaptureService instance;
    private static boolean previewVisible;
    private ResultReceiver client;
    private NativeSoloRecorder soloRecorder;
    private PowerManager.WakeLock captureWakeLock;

    static void attachActivity(MainActivity owner) {
        activity = new WeakReference<>(owner);
    }

    static void detachActivity(MainActivity owner) {
        if (activity.get() == owner) activity.clear();
    }

    static String soloStatus() {
        return soloState;
    }

    static boolean hasSoloCapture() {
        return !"idle".equals(soloState);
    }

    static int soloFrameRateFps() {
        CaptureService service = instance;
        return service == null || service.soloRecorder == null
            ? NativeSoloRecorder.DEFAULT_FRAME_RATE_FPS : service.soloRecorder.effectiveFrameRateFps();
    }

    static void showPreview(boolean visible) {
        previewVisible = visible;
        if (instance != null && instance.soloRecorder != null) {
            instance.soloRecorder.setPreviewEnabled(visible);
        }
    }

    static void adjustSoloControls(float zoomRatio, int exposureIndex) {
        CaptureService service = instance;
        if (service != null && service.soloRecorder != null) {
            service.soloRecorder.adjustControls(zoomRatio, exposureIndex);
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        instance = this;
        NotificationManager manager = getSystemService(NotificationManager.class);
        manager.createNotificationChannel(new NotificationChannel(
            CHANNEL, "Camera and microphone", NotificationManager.IMPORTANCE_LOW));
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null) {
            stopSelf();
            return START_NOT_STICKY;
        }
        if (ACTION_STOP.equals(intent.getAction())) {
            if (soloRecorder != null) {
                emitSolo("stopping", null, 0, null);
                soloRecorder.stop();
            } else if (client != null) {
                client.send(STOP_REQUESTED, null);
                new Handler(Looper.getMainLooper()).postDelayed(() -> stopSelf(startId), 5000);
            } else stopSelf();
            return START_NOT_STICKY;
        }

        boolean solo = ACTION_RECORD_SOLO.equals(intent.getAction());
        client = Build.VERSION.SDK_INT >= 33
            ? intent.getParcelableExtra(REPLY, ResultReceiver.class)
            : intent.getParcelableExtra(REPLY);
        PendingIntent open = PendingIntent.getActivity(this, NOTIFICATION,
            new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        PendingIntent stop = PendingIntent.getService(this, NOTIFICATION,
            new Intent(this, CaptureService.class).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.ic_menu_camera)
            .setContentTitle("Castcorder camera and microphone are on")
            .setContentIntent(open)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setOngoing(true)
            .addAction(new Notification.Action.Builder(null, "Stop camera and mic", stop).build())
            .build();
        try {
            if (Build.VERSION.SDK_INT >= 30) {
                startForeground(NOTIFICATION, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA
                    | ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
            } else {
                startForeground(NOTIFICATION, notification);
            }
            if (solo) {
                startSolo(intent.getStringExtra(SOLO_NAME),
                    intent.getStringExtra(SOLO_VIDEO_CODEC),
                    intent.getIntExtra(SOLO_VIDEO_BITRATE_BPS, NativeSoloRecorder.DEFAULT_VIDEO_BITRATE_BPS),
                    intent.getIntExtra(SOLO_FPS, NativeSoloRecorder.DEFAULT_FRAME_RATE_FPS),
                    intent.getStringExtra(SOLO_CAMERA_ID),
                    intent.getIntExtra(SOLO_MICROPHONE_ID, -1),
                    intent.getFloatExtra(SOLO_ZOOM, 1.0f),
                    intent.getIntExtra(SOLO_EXPOSURE, 0));
            }
            else if (client != null) client.send(READY, null);
        } catch (RuntimeException error) {
            if (solo) failSolo("Android could not start camera and microphone recording.");
            else if (client != null) client.send(FAILED, null);
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    private void startSolo(String name, String codec, int videoBitrateBps, int frameRateFps, String cameraId,
            int microphoneId, float zoomRatio, int exposureIndex) {
        if (soloRecorder != null) return;
        emitSolo("starting", null, 0, null);
        PowerManager manager = getSystemService(PowerManager.class);
        captureWakeLock = manager.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Castcorder:recording");
        captureWakeLock.setReferenceCounted(false);
        captureWakeLock.acquire();
        soloRecorder = new NativeSoloRecorder(this, new NativeSoloRecorder.Listener() {
            @Override
            public void onStarted(Uri uri, String displayName) {
                if (!"stopping".equals(soloState)) emitSolo("recording", null, 0, null);
            }

            @Override
            public void onStopped(Uri uri, String displayName, long sizeBytes) {
                SharedPreferences preferences = getSharedPreferences(SOLO_PREFERENCES, MODE_PRIVATE);
                Set<String> ids = new HashSet<>(preferences.getStringSet(SOLO_DOWNLOAD_IDS, Collections.emptySet()));
                ids.add(uri.getLastPathSegment());
                preferences.edit().putStringSet(SOLO_DOWNLOAD_IDS, ids).apply();
                emitSolo("saved", displayName, sizeBytes, null);
                stopSelf();
            }

            @Override
            public void onError(String message) {
                failSolo(message);
            }

            @Override
            public void onPreview(String image, int rotationDegrees, boolean frontFacing) {
                MainActivity owner = activity.get();
                if (owner != null && previewVisible) owner.onNativePreview(image, rotationDegrees, frontFacing);
            }
        });
        soloRecorder.setPreviewEnabled(previewVisible);
        soloRecorder.start(name,
            codec == null ? NativeSoloRecorder.VIDEO_CODEC_H264 : codec,
            videoBitrateBps, frameRateFps, cameraId, microphoneId, zoomRatio, exposureIndex);
    }

    private void failSolo(String message) {
        emitSolo("failed", null, 0, message);
        stopSelf();
    }

    private void emitSolo(String phase, String name, long bytes, String error) {
        soloState = "saved".equals(phase) || "failed".equals(phase) ? "idle" : phase;
        MainActivity owner = activity.get();
        if (owner != null) owner.onNativeSoloState(phase, name, bytes, error);
    }

    @Override
    public void onDestroy() {
        if (soloRecorder != null) {
            soloRecorder.close();
            soloRecorder = null;
        }
        if (captureWakeLock != null && captureWakeLock.isHeld()) captureWakeLock.release();
        captureWakeLock = null;
        if (instance == this) {
            instance = null;
            soloState = "idle";
        }
        client = null;
        stopForeground(STOP_FOREGROUND_REMOVE);
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }
}
