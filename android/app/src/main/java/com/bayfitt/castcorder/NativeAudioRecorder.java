// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import android.content.ContentValues;
import android.content.Context;
import android.media.AudioDeviceInfo;
import android.media.MediaRecorder;
import android.net.Uri;
import android.os.Build;
import android.os.Environment;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.os.ParcelFileDescriptor;

import java.io.IOException;
import java.text.SimpleDateFormat;
import java.util.Date;
import java.util.Locale;
import java.util.concurrent.atomic.AtomicBoolean;

/** Records microphone-only AAC-LC audio into an app-owned MPEG-4 .m4a file. */
final class NativeAudioRecorder {
    static final int DEFAULT_AUDIO_BITRATE_BPS = 96_000;
    private static final int SAMPLE_RATE_HZ = 44_100;

    interface Listener {
        void onStarted(Uri uri, String displayName);
        void onStopped(Uri uri, String displayName, long sizeBytes);
        void onError(String message);
    }

    private final Context context;
    private final Listener listener;
    private final AtomicBoolean finished = new AtomicBoolean(false);
    private MediaRecorder recorder;
    private ParcelFileDescriptor outputDescriptor;
    private Uri pendingUri;
    private String displayName;
    private boolean started;

    NativeAudioRecorder(Context context, Listener listener) {
        if (context == null) throw new IllegalArgumentException("Context is required.");
        if (listener == null) throw new IllegalArgumentException("Listener is required.");
        this.context = context.getApplicationContext();
        this.listener = listener;
    }

    void start(String requestedName, int requestedBitrateBps, int microphoneId) {
        if (recorder != null || pendingUri != null || finished.get()) return;
        displayName = makeDisplayName(requestedName);
        try {
            pendingUri = createPendingAudio(displayName);
            if (pendingUri == null) throw new IOException("MediaStore did not create an audio recording row.");
            outputDescriptor = context.getContentResolver().openFileDescriptor(pendingUri, "w");
            if (outputDescriptor == null) throw new IOException("MediaStore could not open the audio recording.");

            recorder = Build.VERSION.SDK_INT >= 31
                ? new MediaRecorder(context)
                : new MediaRecorder();
            recorder.setAudioSource(MediaRecorder.AudioSource.MIC);
            AudioDeviceInfo microphone = NativeSoloRecorder.findInputDevice(context, microphoneId);
            if (microphone != null) {
                try { recorder.setPreferredDevice(microphone); } catch (RuntimeException ignored) {}
            }
            recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
            recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC);
            recorder.setAudioSamplingRate(SAMPLE_RATE_HZ);
            recorder.setAudioEncodingBitRate(clampBitrate(requestedBitrateBps));
            recorder.setOutputFile(outputDescriptor.getFileDescriptor());
            recorder.setOnErrorListener((source, what, extra) -> {
                fail("Android stopped the audio recording unexpectedly.");
            });
            recorder.prepare();
            recorder.start();
            started = true;
            listener.onStarted(pendingUri, displayName);
        } catch (IOException | RuntimeException failure) {
            fail(errorMessage("Android could not start AAC audio recording.", failure));
        }
    }

    void stop() {
        if (!finished.compareAndSet(false, true)) return;
        Uri uri = pendingUri;
        String name = displayName;
        try {
            if (!started || recorder == null || uri == null) {
                throw new IllegalStateException("The audio recorder did not start.");
            }
            recorder.stop();
            releaseRecorder();
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.IS_PENDING, 0);
            if (context.getContentResolver().update(uri, values, null, null) <= 0) {
                throw new IOException("MediaStore could not publish the finished audio file.");
            }
            long bytes = querySize(uri);
            clearState();
            listener.onStopped(uri, name, bytes);
        } catch (IOException | RuntimeException failure) {
            releaseRecorder();
            deletePending(uri);
            clearState();
            listener.onError(errorMessage("The audio recording could not be finalized.", failure));
        }
    }

    /** Stops and releases the recorder if the owning service is being destroyed. */
    void close() {
        if (pendingUri != null && !finished.get()) stop();
        else releaseRecorder();
    }

    private void fail(String message) {
        if (!finished.compareAndSet(false, true)) return;
        Uri uri = pendingUri;
        releaseRecorder();
        deletePending(uri);
        clearState();
        listener.onError(message);
    }

    private Uri createPendingAudio(String name) {
        ContentValues values = new ContentValues();
        values.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
        values.put(MediaStore.MediaColumns.MIME_TYPE, "audio/mp4");
        values.put(MediaStore.MediaColumns.RELATIVE_PATH,
            Environment.DIRECTORY_MUSIC + "/Castcorder/");
        values.put(MediaStore.MediaColumns.IS_PENDING, 1);
        return context.getContentResolver().insert(MediaStore.Audio.Media.EXTERNAL_CONTENT_URI, values);
    }

    private long querySize(Uri uri) {
        if (uri == null) return 0L;
        try (android.database.Cursor cursor = context.getContentResolver().query(uri,
                new String[] {OpenableColumns.SIZE}, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && !cursor.isNull(0)) return cursor.getLong(0);
        } catch (RuntimeException ignored) {
            // The recording is already finalized; a missing size does not invalidate its row.
        }
        return 0L;
    }

    private void deletePending(Uri uri) {
        if (uri == null) return;
        try { context.getContentResolver().delete(uri, null, null); } catch (RuntimeException ignored) {}
    }

    private void releaseRecorder() {
        if (recorder != null) {
            try { recorder.setOnErrorListener(null); } catch (RuntimeException ignored) {}
            try { recorder.release(); } catch (RuntimeException ignored) {}
            recorder = null;
        }
        if (outputDescriptor != null) {
            try { outputDescriptor.close(); } catch (IOException ignored) {}
            outputDescriptor = null;
        }
    }

    private void clearState() {
        pendingUri = null;
        displayName = null;
        started = false;
    }

    private static int clampBitrate(int requested) {
        int value = requested > 0 ? requested : DEFAULT_AUDIO_BITRATE_BPS;
        return Math.max(32_000, Math.min(value, 256_000));
    }

    private static String makeDisplayName(String requested) {
        String base = requested == null ? "" : requested.trim();
        if (base.isEmpty()) {
            base = "Castcorder-" + new SimpleDateFormat("yyyyMMdd-HHmmss", Locale.US).format(new Date());
        }
        base = base.replaceAll("[^\\p{L}\\p{N}._ -]", "_").trim();
        while (base.startsWith(".")) base = base.substring(1);
        if (base.isEmpty()) base = "Castcorder-audio";
        String lower = base.toLowerCase(Locale.ROOT);
        if (lower.endsWith(".m4a")) base = base.substring(0, base.length() - 4);
        else if (lower.endsWith(".mp4")) base = base.substring(0, base.length() - 4);
        if (base.length() > 90) base = base.substring(0, 90).trim();
        return base + ".m4a";
    }

    private static String errorMessage(String prefix, Throwable error) {
        String detail = error == null ? null : error.getMessage();
        if (detail == null || detail.trim().isEmpty()) return prefix;
        String safe = detail.replaceAll("(?:/[^\\s:]+)+", "<path>").trim();
        if (safe.length() > 180) safe = safe.substring(0, 180);
        return prefix + " " + safe;
    }
}
