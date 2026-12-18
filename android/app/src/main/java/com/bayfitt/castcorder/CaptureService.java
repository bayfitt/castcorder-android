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

/** Keeps a single room, video, or audio capture session alive in the foreground. */
public final class CaptureService extends Service {
    static final String REPLY = "capture_reply";
    static final String ACTION_RECORD_SOLO = "com.bayfitt.castcorder.action.RECORD_SOLO";
    static final String ACTION_RECORD_AUDIO = "com.bayfitt.castcorder.action.RECORD_AUDIO";
    static final String SOLO_NAME = "capture_name";
    static final String SOLO_VIDEO_CODEC = "capture_video_codec";
    static final String SOLO_VIDEO_BITRATE_BPS = "capture_video_bitrate_bps";
    static final String SOLO_AUDIO_BITRATE_BPS = "capture_audio_bitrate_bps";
    static final String SOLO_FPS = "capture_fps";
    static final String SOLO_CAMERA_ID = "capture_camera_id";
    static final String SOLO_MICROPHONE_ID = "capture_microphone_id";
    static final String SOLO_ZOOM = "capture_zoom_ratio";
    static final String SOLO_EXPOSURE = "capture_exposure_index";
    static final String SOLO_PREFERENCES = "castcorder-native-recordings";
    static final String SOLO_DOWNLOAD_IDS = "downloads";
    static final String SOLO_AUDIO_DOWNLOAD_IDS = "audio-downloads";
    static final int READY = 1;
    static final int FAILED = 2;
    static final int STOP_REQUESTED = 3;
    static final String ACTION_STOP = "com.bayfitt.castcorder.action.STOP_CAPTURE";
    private static final String CHANNEL = "castcorder-capture";
    private static final int NOTIFICATION = 2702;

    private static WeakReference<MainActivity> activity = new WeakReference<>(null);
    private static volatile String soloState = "idle";
    private static volatile String soloKind = "";
    private static volatile boolean roomActive;
    private static CaptureService instance;
    private static boolean previewVisible;
    private ResultReceiver client;
    private NativeSoloRecorder soloRecorder;
    private NativeAudioRecorder audioRecorder;
    private PowerManager.WakeLock captureWakeLock;
    private boolean roomCaptureActive;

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

    static String soloKind() {
        return hasSoloCapture() ? soloKind : "";
    }

    static boolean isRoomCaptureActive() {
        return roomActive || (instance != null && instance.roomCaptureActive);
    }

    static boolean isRoomActive() {
        return roomActive;
    }

    static void setRoomActive(boolean active) {
        roomActive = active;
    }

    static boolean isAudioSoloCapture() {
        return hasSoloCapture() && "audio".equals(soloKind);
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
            } else if (audioRecorder != null) {
                emitSolo("stopping", null, 0, null);
                audioRecorder.stop();
            } else if (client != null) {
                client.send(STOP_REQUESTED, null);
                new Handler(Looper.getMainLooper()).postDelayed(() -> stopSelf(startId), 5000);
            } else stopSelf();
            return START_NOT_STICKY;
        }

        boolean audioOnly = ACTION_RECORD_AUDIO.equals(intent.getAction());
        boolean videoSolo = ACTION_RECORD_SOLO.equals(intent.getAction());
        boolean solo = audioOnly || videoSolo;
        String requestedKind = audioOnly ? "audio" : "video";
        if (solo && (hasSoloCapture() || isRoomCaptureActive() || client != null)) {
            reportSoloFailure("Stop the active room or recording before starting another capture.", requestedKind);
            return START_NOT_STICKY;
        }
        if (!solo && hasSoloCapture()) {
            ResultReceiver rejected = Build.VERSION.SDK_INT >= 33
                ? intent.getParcelableExtra(REPLY, ResultReceiver.class)
                : intent.getParcelableExtra(REPLY);
            if (rejected != null) rejected.send(FAILED, null);
            return START_NOT_STICKY;
        }
        if (!solo) {
            client = Build.VERSION.SDK_INT >= 33
                ? intent.getParcelableExtra(REPLY, ResultReceiver.class)
                : intent.getParcelableExtra(REPLY);
            roomCaptureActive = true;
        }

        PendingIntent open = PendingIntent.getActivity(this, NOTIFICATION,
            new Intent(this, MainActivity.class), PendingIntent.FLAG_IMMUTABLE);
        PendingIntent stop = PendingIntent.getService(this, NOTIFICATION,
            new Intent(this, CaptureService.class).setAction(ACTION_STOP), PendingIntent.FLAG_IMMUTABLE);
        Notification notification = new Notification.Builder(this, CHANNEL)
            .setSmallIcon(android.R.drawable.ic_menu_camera)
            .setContentTitle(audioOnly ? "Castcorder audio recording is on"
                : videoSolo ? "Castcorder video recording is on" : "Castcorder camera and microphone are on")
            .setContentIntent(open)
            .setCategory(Notification.CATEGORY_SERVICE)
            .setOngoing(true)
            .addAction(new Notification.Action.Builder(null,
                audioOnly ? "Stop audio recording" : videoSolo ? "Stop video recording" : "Stop camera and mic", stop).build())
            .build();
        try {
            if (Build.VERSION.SDK_INT >= 30) {
                int foregroundType = audioOnly ? ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                    : ServiceInfo.FOREGROUND_SERVICE_TYPE_CAMERA | ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
                startForeground(NOTIFICATION, notification, foregroundType);
            } else if (audioOnly && Build.VERSION.SDK_INT >= 29) {
                // API 29 has typed startForeground but no microphone service type yet. Use no
                // camera type so audio-only recording does not require camera permission.
                startForeground(NOTIFICATION, notification, ServiceInfo.FOREGROUND_SERVICE_TYPE_NONE);
            } else {
                startForeground(NOTIFICATION, notification);
            }
            if (videoSolo) {
                startSolo(intent.getStringExtra(SOLO_NAME),
                    intent.getStringExtra(SOLO_VIDEO_CODEC),
                    intent.getIntExtra(SOLO_VIDEO_BITRATE_BPS, NativeSoloRecorder.DEFAULT_VIDEO_BITRATE_BPS),
                    intent.getIntExtra(SOLO_FPS, NativeSoloRecorder.DEFAULT_FRAME_RATE_FPS),
                    intent.getStringExtra(SOLO_CAMERA_ID),
                    intent.getIntExtra(SOLO_MICROPHONE_ID, -1),
                    intent.getFloatExtra(SOLO_ZOOM, 1.0f),
                    intent.getIntExtra(SOLO_EXPOSURE, 0));
            } else if (audioOnly) {
                startAudioSolo(intent.getStringExtra(SOLO_NAME),
                    intent.getIntExtra(SOLO_AUDIO_BITRATE_BPS, NativeAudioRecorder.DEFAULT_AUDIO_BITRATE_BPS),
                    intent.getIntExtra(SOLO_MICROPHONE_ID, -1));
            } else if (client != null) client.send(READY, null);
        } catch (RuntimeException error) {
            if (solo) {
                failSolo(audioOnly ? "Android could not start microphone recording."
                    : "Android could not start camera and microphone recording.", requestedKind, true);
            } else {
                roomCaptureActive = false;
                if (client != null) client.send(FAILED, null);
                stopSelf();
            }
        }
        return START_NOT_STICKY;
    }

    private void startSolo(String name, String codec, int videoBitrateBps, int frameRateFps, String cameraId,
            int microphoneId, float zoomRatio, int exposureIndex) {
        if (soloRecorder != null) return;
        soloKind = "video";
        emitSolo("starting", null, 0, null);
        acquireCaptureWakeLock();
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
                failSolo(message, "video", true);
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

    private void startAudioSolo(String name, int bitrateBps, int microphoneId) {
        if (audioRecorder != null) return;
        soloKind = "audio";
        emitSolo("starting", null, 0, null);
        acquireCaptureWakeLock();
        audioRecorder = new NativeAudioRecorder(this, new NativeAudioRecorder.Listener() {
            @Override
            public void onStarted(Uri uri, String displayName) {
                if (!"stopping".equals(soloState)) emitSolo("recording", null, 0, null);
            }

            @Override
            public void onStopped(Uri uri, String displayName, long sizeBytes) {
                SharedPreferences preferences = getSharedPreferences(SOLO_PREFERENCES, MODE_PRIVATE);
                Set<String> ids = new HashSet<>(preferences.getStringSet(SOLO_AUDIO_DOWNLOAD_IDS, Collections.emptySet()));
                ids.add(uri.getLastPathSegment());
                preferences.edit().putStringSet(SOLO_AUDIO_DOWNLOAD_IDS, ids).apply();
                emitSolo("saved", displayName, sizeBytes, null);
                stopSelf();
            }

            @Override
            public void onError(String message) {
                failSolo(message, "audio", true);
            }
        });
        audioRecorder.start(name, bitrateBps, microphoneId);
    }

    private void acquireCaptureWakeLock() {
        PowerManager manager = getSystemService(PowerManager.class);
        if (manager == null) throw new IllegalStateException("Android power service is unavailable.");
        captureWakeLock = manager.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "Castcorder:recording");
        captureWakeLock.setReferenceCounted(false);
        captureWakeLock.acquire();
    }

    private void failSolo(String message, String kind, boolean stopService) {
        emitSolo("failed", null, 0, message, kind);
        if (stopService) stopSelf();
    }

    private void reportSoloFailure(String message, String kind) {
        MainActivity owner = activity.get();
        if (owner != null) owner.onNativeSoloState("failed", "", 0, message, kind);
    }

    private void emitSolo(String phase, String name, long bytes, String error) {
        emitSolo(phase, name, bytes, error, soloKind);
    }

    private void emitSolo(String phase, String name, long bytes, String error, String kind) {
        soloState = "saved".equals(phase) || "failed".equals(phase) ? "idle" : phase;
        MainActivity owner = activity.get();
        if (owner != null) owner.onNativeSoloState(phase, name, bytes, error, kind);
        if ("saved".equals(phase) || "failed".equals(phase)) soloKind = "";
    }

    @Override
    public void onDestroy() {
        roomCaptureActive = false;
        if (soloRecorder != null) {
            soloRecorder.close();
            soloRecorder = null;
        }
        if (audioRecorder != null) {
            audioRecorder.close();
            audioRecorder = null;
        }
        if (captureWakeLock != null && captureWakeLock.isHeld()) captureWakeLock.release();
        captureWakeLock = null;
        if (instance == this) {
            instance = null;
            soloState = "idle";
            soloKind = "";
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
