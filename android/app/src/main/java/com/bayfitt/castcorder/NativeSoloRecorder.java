package com.bayfitt.castcorder;

import android.Manifest;
import android.media.AudioDeviceInfo;
import android.media.AudioManager;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.ImageFormat;
import android.graphics.Rect;
import android.graphics.YuvImage;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaCodecInfo;
import android.media.MediaCodecList;
import android.media.MediaRecorder;
import android.net.Uri;
import android.os.Environment;
import android.os.Build;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.os.SystemClock;
import android.provider.MediaStore;
import android.provider.OpenableColumns;
import android.util.Base64;
import android.util.Range;
import android.util.Size;
import android.view.Display;
import android.view.Surface;
import android.view.WindowManager;

import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.text.SimpleDateFormat;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collections;
import java.util.Date;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicReference;
import org.json.JSONArray;
import org.json.JSONException;
import org.json.JSONObject;

/**
 * Camera2/MediaRecorder implementation for a single local video take.
 *
 * The owner must start this object from a visible Activity while its camera and microphone
 * permissions are granted, and keep it alive from a camera|microphone foreground service.
 * All camera and recorder operations are serialized on a private HandlerThread. Listener
 * methods run on the main thread. The recorded MP4 is never mirrored; preview JPEGs are also
 * unmirrored and carry rotation/front-facing metadata for the UI to display as a selfie view.
 */
public final class NativeSoloRecorder implements AutoCloseable {
    public interface Listener {
        void onStarted(Uri uri, String displayName);
        void onStopped(Uri uri, String displayName, long sizeBytes);
        void onError(String message);

        /** Called only while preview is enabled. JPEG pixels are unrotated and unmirrored. */
        default void onPreview(String base64Jpeg, int rotationDegrees, boolean frontFacing) {}
    }

    private static final int STATE_IDLE = 0;
    private static final int STATE_OPENING = 1;
    private static final int STATE_CONFIGURING = 2;
    private static final int STATE_RECORDING = 3;
    private static final int STATE_STOPPING = 4;

    private static final int TARGET_WIDTH = 1280;
    private static final int TARGET_HEIGHT = 720;
    private static final int TARGET_FPS = 30;
    static final int DEFAULT_FRAME_RATE_FPS = TARGET_FPS;
    private static final int PREVIEW_WIDTH = 320;
    private static final int PREVIEW_HEIGHT = 240;
    private static final long PREVIEW_INTERVAL_MS = 50;
    static final String VIDEO_CODEC_H264 = "h264";
    static final String VIDEO_CODEC_HEVC = "hevc";
    static final int DEFAULT_VIDEO_BITRATE_BPS = 4_000_000;
    static final int AUDIO_BITRATE_BPS = 96_000;
    private static final int[] VIDEO_BITRATE_CHOICES_BPS = {
        2_000_000, 4_000_000, 6_000_000, 8_000_000
    };

    private final Context appContext;
    private final ContentResolver resolver;
    private final Listener listener;
    private final CameraManager cameraManager;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final HandlerThread cameraThread;
    private final Handler cameraHandler;
    private final HandlerThread previewThread;
    private final Handler previewHandler;
    private final AtomicBoolean closed = new AtomicBoolean(false);
    private final AtomicBoolean previewDeliveryScheduled = new AtomicBoolean(false);
    private final AtomicReference<PreviewFrame> pendingPreviewFrame = new AtomicReference<>();

    private volatile boolean previewEnabled = true;
    private volatile long generation;
    private volatile int state = STATE_IDLE;
    private Uri pendingUri;
    private String displayName;
    private String cameraId;
    private CameraCharacteristics activeCameraCharacteristics;
    private boolean frontFacing;
    private int sensorOrientation;
    private int rotationDegrees;
    private StreamConfigurationMap activeStreamMap;
    private String preferredCameraId;
    private int preferredMicrophoneId = -1;
    private float requestedZoomRatio = 1.0f;
    private float activeZoomRatio = 1.0f;
    private boolean zoomRatioControlSupported;
    private int requestedExposureIndex;
    private int activeExposureIndex;
    private boolean exposureCompensationSupported;
    private List<Size> encoderSizes = Collections.emptyList();
    private int sizeIndex;
    private Range<Integer> targetFpsRange;
    private CameraDevice cameraDevice;
    private CameraCaptureSession captureSession;
    private CaptureRequest.Builder recordingRequestBuilder;
    private MediaRecorder mediaRecorder;
    private ParcelFileDescriptor outputDescriptor;
    private ImageReader imageReader;
    private boolean previewInSession;
    private boolean previewFallbackUsed;
    private volatile long lastPreviewTimeMs;
    private byte[] previewNv21Buffer;
    private final PreviewByteArrayOutputStream previewJpegBytes =
        new PreviewByteArrayOutputStream(24 * 1024);
    private String activeVideoCodec = VIDEO_CODEC_H264;
    private int activeVideoBitrateBps = DEFAULT_VIDEO_BITRATE_BPS;
    private int requestedFrameRateFps = DEFAULT_FRAME_RATE_FPS;
    private volatile int activeFrameRateFps = DEFAULT_FRAME_RATE_FPS;
    private boolean codecFallbackUsed;

    public NativeSoloRecorder(Context context, Listener listener) {
        if (context == null) throw new IllegalArgumentException("Context is required.");
        if (listener == null) throw new IllegalArgumentException("Listener is required.");
        appContext = context.getApplicationContext();
        resolver = appContext.getContentResolver();
        this.listener = listener;
        cameraManager = appContext.getSystemService(CameraManager.class);
        cameraThread = new HandlerThread("CastcorderNativeRecorder");
        cameraThread.start();
        cameraHandler = new Handler(cameraThread.getLooper());
        previewThread = new HandlerThread("CastcorderSoloPreview");
        previewThread.start();
        previewHandler = new Handler(previewThread.getLooper());
    }

    /** Starts a new MP4 in Movies/Castcorder using the compatibility H.264 profile. */
    public void start(String requestedDisplayName) {
        start(requestedDisplayName, VIDEO_CODEC_H264, DEFAULT_VIDEO_BITRATE_BPS,
            null, -1, 1.0f, 0);
    }

    /** Starts a new MP4 using the requested codec and target video bitrate. */
    public void start(String requestedDisplayName, String requestedCodec, int videoBitrateBps) {
        start(requestedDisplayName, requestedCodec, videoBitrateBps, null, -1, 1.0f, 0);
    }

    /** Starts using explicit camera, audio input, zoom, and AE-compensation settings. */
    public void start(String requestedDisplayName, String requestedCodec, int videoBitrateBps,
            String cameraId, int microphoneId, float zoomRatio, int exposureIndex) {
        start(requestedDisplayName, requestedCodec, videoBitrateBps, DEFAULT_FRAME_RATE_FPS,
            cameraId, microphoneId, zoomRatio, exposureIndex);
    }

    /** Starts using a runtime-supported capture rate plus camera and audio selections. */
    public void start(String requestedDisplayName, String requestedCodec, int videoBitrateBps,
            int frameRateFps, String cameraId, int microphoneId, float zoomRatio, int exposureIndex) {
        if (closed.get()) {
            postError(generation, "The native recorder has already been closed.");
            return;
        }
        final String safeName = makeDisplayName(requestedDisplayName);
        final String codec = normalizeCodec(requestedCodec);
        final String selectedCameraId = cameraId == null || cameraId.trim().isEmpty() ? null : cameraId.trim();
        final float selectedZoomRatio = Float.isFinite(zoomRatio) ? Math.max(0.1f, zoomRatio) : 1.0f;
        cameraHandler.post(() -> startOnCameraThread(safeName, codec, videoBitrateBps, frameRateFps,
            selectedCameraId, microphoneId, selectedZoomRatio, exposureIndex));
    }

    /**
     * Describes codec and target-bitrate profiles that the runtime encoders advertise for
     * 720p30. H.264 remains the compatibility path; MediaRecorder.prepare() is the final
     * authority on vendor implementations that advertise incomplete capability ranges.
     */
    static JSONObject getCapabilities(Context context) {
        JSONObject result = new JSONObject();
        JSONArray codecs = new JSONArray();
        JSONArray cameras = new JSONArray();
        JSONArray microphones = new JSONArray();
        JSONObject bitratesByCodec = new JSONObject();
        int[] h264Bitrates = supportedBitrates("video/avc");
        if (h264Bitrates.length == 0) h264Bitrates = new int[] { DEFAULT_VIDEO_BITRATE_BPS };
        int[] hevcBitrates = supportedBitrates("video/hevc");
        boolean cameraSupportsHevc = false;

        try {
            bitratesByCodec.put(VIDEO_CODEC_H264, toJsonArray(h264Bitrates));
            if (hevcBitrates.length > 0) {
                bitratesByCodec.put(VIDEO_CODEC_HEVC, toJsonArray(hevcBitrates));
            }
            CameraManager cameraManager = context.getSystemService(CameraManager.class);
            if (cameraManager != null) {
                for (String id : cameraManager.getCameraIdList()) {
                    CameraCharacteristics characteristics = cameraManager.getCameraCharacteristics(id);
                    Integer facingValue = characteristics.get(CameraCharacteristics.LENS_FACING);
                    String facing = facingValue != null && facingValue == CameraCharacteristics.LENS_FACING_FRONT
                        ? "front" : facingValue != null && facingValue == CameraCharacteristics.LENS_FACING_BACK
                        ? "rear" : facingValue != null && facingValue == CameraCharacteristics.LENS_FACING_EXTERNAL
                        ? "external" : "unknown";
                    float zoomMin = 1.0f;
                    float zoomMax = 1.0f;
                    if (Build.VERSION.SDK_INT >= 30) {
                        Range<Float> zoomRange = characteristics.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE);
                        if (zoomRange != null) {
                            zoomMin = Math.max(0.1f, zoomRange.getLower());
                            zoomMax = Math.max(zoomMin, zoomRange.getUpper());
                        }
                    } else {
                        Float digitalZoom = characteristics.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM);
                        if (digitalZoom != null) zoomMax = Math.max(1.0f, digitalZoom);
                    }
                    Range<Integer> exposureRange = characteristics.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE);
                    android.util.Rational exposureStep = characteristics.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP);
                    StreamConfigurationMap streamMap = characteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
                    int[] h264FrameRates = streamMap == null ? new int[0]
                        : supportedFrameRates(streamMap, characteristics, "video/avc");
                    int[] hevcFrameRates = streamMap == null ? new int[0]
                        : supportedFrameRates(streamMap, characteristics, "video/hevc");
                    cameraSupportsHevc |= hevcFrameRates.length > 0;
                    JSONObject fpsByCodec = new JSONObject();
                    fpsByCodec.put(VIDEO_CODEC_H264, toJsonArray(h264FrameRates));
                    fpsByCodec.put(VIDEO_CODEC_HEVC, toJsonArray(hevcFrameRates));
                    JSONObject camera = new JSONObject();
                    camera.put("id", id);
                    camera.put("label", cameraLabel(id, facing));
                    camera.put("facing", facing);
                    camera.put("zoomMin", zoomMin);
                    camera.put("zoomMax", zoomMax);
                    camera.put("exposureMin", exposureRange == null ? 0 : exposureRange.getLower());
                    camera.put("exposureMax", exposureRange == null ? 0 : exposureRange.getUpper());
                    camera.put("exposureStep", exposureStep == null ? 0.0f : exposureStep.floatValue());
                    camera.put("fpsByCodec", fpsByCodec);
                    cameras.put(camera);
                }
            }
            AudioManager audioManager = context.getSystemService(AudioManager.class);
            if (audioManager != null) {
                AudioDeviceInfo[] inputDevices = audioManager.getDevices(AudioManager.GET_DEVICES_INPUTS);
                Map<String, Integer> labelCounts = new HashMap<>();
                for (AudioDeviceInfo device : inputDevices) {
                    String key = microphoneLabel(device).toLowerCase(Locale.ROOT);
                    labelCounts.put(key, labelCounts.getOrDefault(key, 0) + 1);
                }
                for (AudioDeviceInfo device : inputDevices) {
                    JSONObject microphone = new JSONObject();
                    microphone.put("id", device.getId());
                    String label = microphoneLabel(device);
                    if (labelCounts.getOrDefault(label.toLowerCase(Locale.ROOT), 0) > 1) {
                        label += " · input " + device.getId();
                    }
                    microphone.put("label", label);
                    microphone.put("webLabel", microphoneProductName(device));
                    microphones.put(microphone);
                }
            }
            codecs.put(VIDEO_CODEC_H264);
            if (cameraSupportsHevc && hevcBitrates.length > 0) codecs.put(VIDEO_CODEC_HEVC);
            result.put("videoCodecs", codecs);
            result.put("defaultVideoCodec", VIDEO_CODEC_H264);
            result.put("videoBitratesBps", toJsonArray(h264Bitrates));
            result.put("videoBitratesByCodec", bitratesByCodec);
            result.put("audioCodec", "aac");
            result.put("audioBitrateBps", AUDIO_BITRATE_BPS);
            result.put("width", TARGET_WIDTH);
            result.put("height", TARGET_HEIGHT);
            result.put("framesPerSecond", TARGET_FPS);
            result.put("defaultFrameRateFps", DEFAULT_FRAME_RATE_FPS);
            result.put("cameras", cameras);
            result.put("microphones", microphones);
        } catch (JSONException ignored) {
            // All keys above are constants. Return the capabilities collected so far if a
            // platform implementation rejects an unexpected value.
        } catch (CameraAccessException | RuntimeException ignored) {
            // Some vendor camera/audio services fail capability enumeration; recording still
            // uses the default front camera and system microphone.
        }
        return result;
    }

    /** Finalizes the current take. Repeated calls are safe. */
    public void stop() {
        if (closed.get()) return;
        cameraHandler.post(this::stopOnCameraThread);
    }

    /**
     * Enables/disables small preview JPEG callbacks. Disabling takes effect immediately,
     * including for callbacks already queued to the main thread.
     */
    public void setPreviewEnabled(boolean enabled) {
        previewEnabled = enabled;
        if (enabled) lastPreviewTimeMs = 0L;
        else pendingPreviewFrame.set(null);
    }

    int effectiveFrameRateFps() {
        return activeFrameRateFps;
    }

    /** Updates zoom and exposure on the camera thread while retaining the active recording. */
    void adjustControls(float zoomRatio, int exposureIndex) {
        final float requestedZoom = Float.isFinite(zoomRatio) ? Math.max(0.1f, zoomRatio) : 1.0f;
        cameraHandler.post(() -> {
            if (closed.get()) return;
            requestedZoomRatio = requestedZoom;
            requestedExposureIndex = exposureIndex;
            if (activeCameraCharacteristics == null) return;
            clampActiveControls();
            if (state != STATE_RECORDING || captureSession == null || recordingRequestBuilder == null) return;
            try {
                applyActiveControls(recordingRequestBuilder);
                captureSession.setRepeatingRequest(recordingRequestBuilder.build(), null, cameraHandler);
            } catch (CameraAccessException | IllegalStateException | IllegalArgumentException ignored) {
                // A transient control failure leaves the current capture repeating request in place.
            }
        });
    }

    /** Gracefully finalizes an active take and releases both worker threads. */
    @Override
    public void close() {
        if (!closed.compareAndSet(false, true)) return;
        pendingPreviewFrame.set(null);
        cameraHandler.post(() -> {
            if (state == STATE_RECORDING) {
                finishRecording(generation, false);
            } else if (state != STATE_IDLE) {
                abortCurrentTake();
            } else {
                releaseCameraObjects();
            }
            previewThread.quitSafely();
            cameraThread.quitSafely();
        });
    }

    private void startOnCameraThread(String requestedName, String requestedCodec, int requestedBitrateBps,
            int requestedFrameRateFps,
            String cameraId, int microphoneId, float zoomRatio, int exposureIndex) {
        if (closed.get()) return;
        if (state != STATE_IDLE) {
            postError(generation, "A native recording is already starting or active.");
            return;
        }
        if (appContext.checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED
            || appContext.checkSelfPermission(Manifest.permission.RECORD_AUDIO) != PackageManager.PERMISSION_GRANTED) {
            postError(generation, "Grant camera and microphone permissions before starting a native recording.");
            return;
        }
        long currentGeneration = ++generation;
        displayName = requestedName;
        preferredCameraId = cameraId;
        preferredMicrophoneId = microphoneId;
        requestedZoomRatio = Math.max(0.1f, zoomRatio);
        requestedExposureIndex = exposureIndex;
        this.requestedFrameRateFps = requestedFrameRateFps > 0
            ? requestedFrameRateFps : DEFAULT_FRAME_RATE_FPS;
        activeFrameRateFps = this.requestedFrameRateFps;
        activeVideoCodec = requestedCodec;
        codecFallbackUsed = false;
        int[] requestedCodecBitrates = supportedBitrates(mimeForCodec(activeVideoCodec));
        if (requestedCodecBitrates.length == 0 && VIDEO_CODEC_HEVC.equals(activeVideoCodec)) {
            activeVideoCodec = VIDEO_CODEC_H264;
            codecFallbackUsed = true;
            requestedCodecBitrates = supportedBitrates("video/avc");
        }
        if (requestedCodecBitrates.length == 0) {
            requestedCodecBitrates = new int[] { DEFAULT_VIDEO_BITRATE_BPS };
        }
        activeVideoBitrateBps = closestBitrate(requestedCodecBitrates, requestedBitrateBps);
        state = STATE_OPENING;
        previewFallbackUsed = false;
        previewInSession = false;
        lastPreviewTimeMs = 0L;

        try {
            chooseCameraAndStreams();
            pendingUri = createPendingVideo(displayName);
            if (pendingUri == null) throw new IOException("Could not create the pending video in Movies/Castcorder.");
            openCamera(currentGeneration);
        } catch (Exception error) {
            failCurrentTake(currentGeneration, errorMessage("Could not start the camera recording.", error));
        }
    }

    private void chooseCameraAndStreams() throws CameraAccessException, IOException {
        String selectedId = null;
        CameraCharacteristics selectedCharacteristics = null;
        String[] cameraIds = cameraManager.getCameraIdList();
        if (preferredCameraId != null) {
            for (String id : cameraIds) {
                if (preferredCameraId.equals(id)) {
                    selectedId = id;
                    selectedCharacteristics = cameraManager.getCameraCharacteristics(id);
                    break;
                }
            }
        }
        if (selectedCharacteristics == null) {
            for (String id : cameraIds) {
                CameraCharacteristics characteristics = cameraManager.getCameraCharacteristics(id);
                Integer facing = characteristics.get(CameraCharacteristics.LENS_FACING);
                if (selectedId == null) {
                    selectedId = id;
                    selectedCharacteristics = characteristics;
                }
                if (facing != null && facing == CameraCharacteristics.LENS_FACING_FRONT) {
                    selectedId = id;
                    selectedCharacteristics = characteristics;
                    break;
                }
            }
        }
        if (selectedId == null || selectedCharacteristics == null) throw new IOException("No camera is available.");

        cameraId = selectedId;
        activeCameraCharacteristics = selectedCharacteristics;
        Integer facing = selectedCharacteristics.get(CameraCharacteristics.LENS_FACING);
        frontFacing = facing != null && facing == CameraCharacteristics.LENS_FACING_FRONT;
        Integer sensor = selectedCharacteristics.get(CameraCharacteristics.SENSOR_ORIENTATION);
        sensorOrientation = sensor == null ? 0 : normalizeRotation(sensor);
        rotationDegrees = calculateRotation(sensorOrientation, frontFacing, currentDisplayRotation());
        clampActiveControls();

        StreamConfigurationMap map = selectedCharacteristics.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        if (map == null) throw new IOException("The selected camera has no output configuration.");
        activeStreamMap = map;
        if (!selectActiveFrameRate(mimeForCodec(activeVideoCodec))
            && VIDEO_CODEC_HEVC.equals(activeVideoCodec)) {
            activeVideoCodec = VIDEO_CODEC_H264;
            codecFallbackUsed = true;
            int[] h264Bitrates = supportedBitrates("video/avc");
            activeVideoBitrateBps = h264Bitrates.length == 0
                ? DEFAULT_VIDEO_BITRATE_BPS : closestBitrate(h264Bitrates, activeVideoBitrateBps);
            selectActiveFrameRate("video/avc");
        }
        Size[] cameraSizes = map.getOutputSizes(MediaRecorder.class);
        if (cameraSizes == null || cameraSizes.length == 0) {
            throw new IOException("The selected camera has no MediaRecorder-compatible video sizes.");
        }
        List<Size> filtered = new ArrayList<>();
        for (Size size : cameraSizes) {
            if (size.getWidth() > 0 && size.getHeight() > 0) filtered.add(size);
        }
        final java.util.Map<Size, Boolean> codecSupport = new java.util.HashMap<>();
        for (Size size : filtered) {
            boolean supported = supportsVideoSize(size, mimeForCodec(activeVideoCodec), activeFrameRateFps);
            codecSupport.put(size, supported);
        }
        Collections.sort(filtered, (left, right) -> {
            boolean leftSupported = Boolean.TRUE.equals(codecSupport.get(left));
            boolean rightSupported = Boolean.TRUE.equals(codecSupport.get(right));
            if (leftSupported != rightSupported) return leftSupported ? -1 : 1;
            return Double.compare(sizeScore(left), sizeScore(right));
        });
        if (filtered.isEmpty()) throw new IOException("The selected camera has no usable video sizes.");
        // If codec introspection is absent or incomplete, MediaRecorder.prepare() remains the
        // final authority and the sorted camera sizes below are tried in order.
        // If no encoder reports a matching size, retain the camera's modes and let
        // MediaRecorder.prepare() determine whether a vendor encoder accepts one.
        encoderSizes = filtered;

        if (previewEnabled) {
            Size previewSize = choosePreviewSize(map.getOutputSizes(ImageFormat.YUV_420_888));
            if (previewSize != null) {
                try {
                    imageReader = ImageReader.newInstance(previewSize.getWidth(), previewSize.getHeight(),
                        ImageFormat.YUV_420_888, 2);
                    imageReader.setOnImageAvailableListener(this::onPreviewImage, previewHandler);
                } catch (RuntimeException ignored) {
                    closeImageReader();
                }
            }
        }
    }

    private boolean selectActiveFrameRate(String mime) {
        int[] supported = supportedFrameRates(activeStreamMap, activeCameraCharacteristics, mime);
        Range<Integer>[] advertisedRanges = activeCameraCharacteristics == null ? null
            : activeCameraCharacteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES);
        if (supported.length > 0) {
            activeFrameRateFps = closestFrameRate(supported, requestedFrameRateFps);
            targetFpsRange = selectFpsRange(advertisedRanges, activeFrameRateFps);
            return true;
        }
        activeFrameRateFps = requestedFrameRateFps > 0 ? requestedFrameRateFps : DEFAULT_FRAME_RATE_FPS;
        targetFpsRange = selectFpsRange(advertisedRanges, activeFrameRateFps);
        if (targetFpsRange != null) {
            if (activeFrameRateFps < targetFpsRange.getLower()) activeFrameRateFps = targetFpsRange.getLower();
            if (activeFrameRateFps > targetFpsRange.getUpper()) activeFrameRateFps = targetFpsRange.getUpper();
        } else {
            activeFrameRateFps = DEFAULT_FRAME_RATE_FPS;
        }
        return false;
    }

    private void openCamera(final long currentGeneration) throws CameraAccessException {
        if (cameraManager == null) throw new CameraAccessException(CameraAccessException.CAMERA_ERROR, "Camera service unavailable.");
        cameraManager.openCamera(cameraId, new CameraDevice.StateCallback() {
            @Override
            public void onOpened(CameraDevice camera) {
                if (isStale(currentGeneration) || state != STATE_OPENING) {
                    camera.close();
                    return;
                }
                cameraHandler.post(() -> {
                    if (isStale(currentGeneration) || state != STATE_OPENING) {
                        camera.close();
                        return;
                    }
                    cameraDevice = camera;
                    startNextSize(currentGeneration);
                });
            }

            @Override
            public void onDisconnected(CameraDevice camera) {
                camera.close();
                cameraHandler.post(() -> {
                    if (cameraDevice == camera) cameraDevice = null;
                    if (!isStale(currentGeneration)) failCurrentTake(currentGeneration, "The camera disconnected while recording was starting.");
                });
            }

            @Override
            public void onError(CameraDevice camera, int error) {
                camera.close();
                cameraHandler.post(() -> {
                    if (cameraDevice == camera) cameraDevice = null;
                    if (!isStale(currentGeneration)) failCurrentTake(currentGeneration, "Android could not open the camera (error " + error + ").");
                });
            }
        }, mainHandler);
    }

    private void startNextSize(long currentGeneration) {
        if (isStale(currentGeneration) || cameraDevice == null) return;
        if (sizeIndex >= encoderSizes.size()) {
            if (VIDEO_CODEC_HEVC.equals(activeVideoCodec) && !codecFallbackUsed) {
                activeVideoCodec = VIDEO_CODEC_H264;
                codecFallbackUsed = true;
                int[] h264Bitrates = supportedBitrates("video/avc");
                activeVideoBitrateBps = h264Bitrates.length == 0
                    ? DEFAULT_VIDEO_BITRATE_BPS : closestBitrate(h264Bitrates, activeVideoBitrateBps);
                selectActiveFrameRate("video/avc");
                Collections.sort(encoderSizes, (left, right) -> {
                    boolean leftSupported = supportsVideoSize(left, "video/avc", activeFrameRateFps);
                    boolean rightSupported = supportsVideoSize(right, "video/avc", activeFrameRateFps);
                    if (leftSupported != rightSupported) return leftSupported ? -1 : 1;
                    return Double.compare(sizeScore(left), sizeScore(right));
                });
                sizeIndex = 0;
                startNextSize(currentGeneration);
                return;
            }
            failCurrentTake(currentGeneration, "No supported camera/encoder size could start an MP4 recording.");
            return;
        }
        Size size = encoderSizes.get(sizeIndex++);
        try {
            prepareRecorder(size, currentGeneration);
            state = STATE_CONFIGURING;
            configureSession(currentGeneration, imageReader != null, size);
        } catch (Exception error) {
            releaseRecorderForRetry();
            startNextSize(currentGeneration);
        }
    }

    private void prepareRecorder(Size size, long currentGeneration) throws IOException {
        releaseRecorderForRetry();
        outputDescriptor = resolver.openFileDescriptor(pendingUri, "w");
        if (outputDescriptor == null) throw new IOException("Could not open the pending MP4 for writing.");

        MediaRecorder recorder = new MediaRecorder();
        mediaRecorder = recorder;
        recorder.setAudioSource(MediaRecorder.AudioSource.CAMCORDER);
        recorder.setVideoSource(MediaRecorder.VideoSource.SURFACE);
        recorder.setOutputFormat(MediaRecorder.OutputFormat.MPEG_4);
        recorder.setVideoEncoder(VIDEO_CODEC_HEVC.equals(activeVideoCodec)
            ? MediaRecorder.VideoEncoder.HEVC : MediaRecorder.VideoEncoder.H264);
        recorder.setAudioEncoder(MediaRecorder.AudioEncoder.AAC);
        recorder.setVideoSize(size.getWidth(), size.getHeight());
        recorder.setVideoFrameRate(activeFrameRateFps);
        recorder.setVideoEncodingBitRate(activeVideoBitrateBps);
        recorder.setAudioSamplingRate(44_100);
        recorder.setAudioChannels(1);
        recorder.setAudioEncodingBitRate(AUDIO_BITRATE_BPS);
        AudioDeviceInfo preferredMicrophone = findInputDevice(appContext, preferredMicrophoneId);
        if (preferredMicrophone != null) {
            try { recorder.setPreferredDevice(preferredMicrophone); } catch (RuntimeException ignored) {}
        }
        recorder.setOrientationHint(rotationDegrees);
        recorder.setOutputFile(outputDescriptor.getFileDescriptor());
        recorder.setOnErrorListener((failedRecorder, what, extra) -> {
            if (generation == currentGeneration && state == STATE_RECORDING) {
                cameraHandler.post(() -> {
                    if (generation == currentGeneration && state == STATE_RECORDING) {
                        failCurrentTake(currentGeneration, "Android reported an error while encoding the MP4 (" + what + ", " + extra + ").");
                    }
                });
            }
        });
        recorder.prepare();
    }

    private void configureSession(long currentGeneration, boolean includePreview, Size activeSize) throws CameraAccessException {
        if (cameraDevice == null || mediaRecorder == null) throw new IllegalStateException("Camera or recorder is unavailable.");
        Surface recorderSurface = mediaRecorder.getSurface();
        List<Surface> surfaces = new ArrayList<>();
        surfaces.add(recorderSurface);
        if (includePreview && imageReader != null) surfaces.add(imageReader.getSurface());
        previewInSession = includePreview && imageReader != null;

        cameraDevice.createCaptureSession(surfaces, new CameraCaptureSession.StateCallback() {
            @Override
            public void onConfigured(CameraCaptureSession session) {
                if (isStale(currentGeneration) || state != STATE_CONFIGURING) {
                    session.close();
                    return;
                }
                captureSession = session;
                try {
                    CaptureRequest.Builder request = cameraDevice.createCaptureRequest(CameraDevice.TEMPLATE_RECORD);
                    request.addTarget(recorderSurface);
                    if (previewInSession && imageReader != null) request.addTarget(imageReader.getSurface());
                    request.set(CaptureRequest.CONTROL_MODE, CaptureRequest.CONTROL_MODE_AUTO);
                    request.set(CaptureRequest.CONTROL_AE_MODE, CaptureRequest.CONTROL_AE_MODE_ON);
                    applyActiveControls(request);
                    if (targetFpsRange != null) request.set(CaptureRequest.CONTROL_AE_TARGET_FPS_RANGE, targetFpsRange);
                    try {
                        request.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_VIDEO);
                    } catch (IllegalArgumentException ignored) {
                        // Fixed-focus cameras can record without an AF mode request.
                    }
                    recordingRequestBuilder = request;
                    session.setRepeatingRequest(recordingRequestBuilder.build(), null, cameraHandler);
                    try {
                        mediaRecorder.start();
                    } catch (RuntimeException startError) {
                        if (includePreview && !previewFallbackUsed) {
                            previewFallbackUsed = true;
                            session.close();
                            captureSession = null;
                            closeImageReader();
                            previewInSession = false;
                            releaseRecorderForRetry();
                            try {
                                prepareRecorder(activeSize, currentGeneration);
                                state = STATE_CONFIGURING;
                                configureSession(currentGeneration, false, activeSize);
                            } catch (Exception retryError) {
                                retrySizeAfterSessionFailure(currentGeneration);
                            }
                        } else {
                            retrySizeAfterSessionFailure(currentGeneration);
                        }
                        return;
                    }
                    state = STATE_RECORDING;
                    postStarted(currentGeneration, pendingUri, displayName);
                } catch (Exception error) {
                    if (previewInSession && !previewFallbackUsed) {
                        previewFallbackUsed = true;
                        session.close();
                        captureSession = null;
                        closeImageReader();
                        previewInSession = false;
                        state = STATE_CONFIGURING;
                        try {
                            configureSession(currentGeneration, false, activeSize);
                        } catch (Exception retryError) {
                            retrySizeAfterSessionFailure(currentGeneration);
                        }
                    } else {
                        retrySizeAfterSessionFailure(currentGeneration);
                    }
                }
            }

            @Override
            public void onConfigureFailed(CameraCaptureSession session) {
                session.close();
                if (isStale(currentGeneration) || state != STATE_CONFIGURING) return;
                if (includePreview && !previewFallbackUsed) {
                    previewFallbackUsed = true;
                    closeImageReader();
                    previewInSession = false;
                    try {
                        configureSession(currentGeneration, false, activeSize);
                    } catch (Exception error) {
                        retrySizeAfterSessionFailure(currentGeneration);
                    }
                } else {
                    retrySizeAfterSessionFailure(currentGeneration);
                }
            }
        }, cameraHandler);
    }

    private void retrySizeAfterSessionFailure(long currentGeneration) {
        if (isStale(currentGeneration)) return;
        if (captureSession != null) {
            captureSession.close();
            captureSession = null;
        }
        recordingRequestBuilder = null;
        releaseRecorderForRetry();
        state = STATE_OPENING;
        startNextSize(currentGeneration);
    }

    private void stopOnCameraThread() {
        if (state == STATE_IDLE || state == STATE_STOPPING) return;
        if (state != STATE_RECORDING) {
            // A Stop pressed during camera/codec setup cancels that attempt and removes its
            // pending MediaStore row. No incomplete or zero-byte item is advertised as a take.
            abortCurrentTake(true);
            return;
        }
        finishRecording(generation, true);
    }

    private void finishRecording(long currentGeneration, boolean notifyListener) {
        if (state != STATE_RECORDING && state != STATE_STOPPING) return;
        state = STATE_STOPPING;
        Uri uri = pendingUri;
        String name = displayName;
        try {
            if (mediaRecorder == null) throw new IllegalStateException("Recorder was released before finalization.");
            mediaRecorder.stop();
            releaseCameraObjects();
            if (uri == null) throw new IOException("The pending MP4 was lost before finalization.");
            ContentValues values = new ContentValues();
            values.put(MediaStore.MediaColumns.IS_PENDING, 0);
            if (resolver.update(uri, values, null, null) <= 0) throw new IOException("MediaStore could not publish the finished MP4.");
            long bytes = querySize(uri);
            clearTakeState();
            if (notifyListener) postStopped(currentGeneration, uri, name, bytes);
        } catch (RuntimeException | IOException error) {
            releaseCameraObjects();
            deletePending(uri);
            clearTakeState();
            if (notifyListener) postError(currentGeneration, errorMessage("The MP4 could not be finalized.", error));
        }
    }

    private void failCurrentTake(long currentGeneration, String message) {
        if (isStale(currentGeneration)) return;
        Uri uri = pendingUri;
        releaseCameraObjects();
        deletePending(uri);
        clearTakeState();
        postError(currentGeneration, message);
    }

    private void abortCurrentTake() {
        abortCurrentTake(false);
    }

    private void abortCurrentTake(boolean notifyListener) {
        String cancelledName = displayName;
        ++generation;
        long cancellationGeneration = generation;
        Uri uri = pendingUri;
        releaseCameraObjects();
        deletePending(uri);
        clearTakeState();
        if (notifyListener) postError(cancellationGeneration,
            "Recording stopped before it started." + (cancelledName == null ? "" : " " + cancelledName));
    }

    private void releaseRecorderForRetry() {
        if (mediaRecorder != null) {
            try { mediaRecorder.reset(); } catch (RuntimeException ignored) {}
            try { mediaRecorder.release(); } catch (RuntimeException ignored) {}
            mediaRecorder = null;
        }
        closeOutputDescriptor();
    }

    private void releaseCameraObjects() {
        recordingRequestBuilder = null;
        if (captureSession != null) {
            try { captureSession.stopRepeating(); } catch (CameraAccessException | IllegalStateException ignored) {}
            try { captureSession.abortCaptures(); } catch (CameraAccessException | IllegalStateException ignored) {}
            try { captureSession.close(); } catch (RuntimeException ignored) {}
            captureSession = null;
        }
        if (cameraDevice != null) {
            try { cameraDevice.close(); } catch (RuntimeException ignored) {}
            cameraDevice = null;
        }
        closeImageReader();
        if (mediaRecorder != null) {
            try { mediaRecorder.reset(); } catch (RuntimeException ignored) {}
            try { mediaRecorder.release(); } catch (RuntimeException ignored) {}
            mediaRecorder = null;
        }
        closeOutputDescriptor();
    }

    private void closeImageReader() {
        if (imageReader != null) {
            try { imageReader.setOnImageAvailableListener(null, null); } catch (RuntimeException ignored) {}
            try { imageReader.close(); } catch (RuntimeException ignored) {}
            imageReader = null;
        }
    }

    private void closeOutputDescriptor() {
        if (outputDescriptor != null) {
            try { outputDescriptor.close(); } catch (IOException ignored) {}
            outputDescriptor = null;
        }
    }

    private void clampActiveControls() {
        if (activeCameraCharacteristics == null) {
            activeZoomRatio = 1.0f;
            activeExposureIndex = 0;
            zoomRatioControlSupported = false;
            exposureCompensationSupported = false;
            return;
        }
        float zoomMinimum = 1.0f;
        float zoomMaximum = 1.0f;
        zoomRatioControlSupported = false;
        if (Build.VERSION.SDK_INT >= 30) {
            Range<Float> zoomRange = activeCameraCharacteristics.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE);
            if (zoomRange != null) {
                zoomMinimum = Math.max(0.1f, zoomRange.getLower());
                zoomMaximum = Math.max(zoomMinimum, zoomRange.getUpper());
                zoomRatioControlSupported = true;
            }
        } else {
            Float digitalZoom = activeCameraCharacteristics.get(CameraCharacteristics.SCALER_AVAILABLE_MAX_DIGITAL_ZOOM);
            if (digitalZoom != null) zoomMaximum = Math.max(1.0f, digitalZoom);
        }
        activeZoomRatio = Math.max(zoomMinimum, Math.min(zoomMaximum, requestedZoomRatio));
        Range<Integer> exposureRange = activeCameraCharacteristics.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE);
        exposureCompensationSupported = exposureRange != null;
        activeExposureIndex = exposureRange == null ? 0 : Math.max(exposureRange.getLower(),
            Math.min(exposureRange.getUpper(), requestedExposureIndex));
    }

    private void applyActiveControls(CaptureRequest.Builder request) {
        if (exposureCompensationSupported) {
            request.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, activeExposureIndex);
        }
        if (zoomRatioControlSupported) {
            request.set(CaptureRequest.CONTROL_ZOOM_RATIO, activeZoomRatio);
        } else {
            Rect crop = cropRegion();
            if (crop != null) request.set(CaptureRequest.SCALER_CROP_REGION, crop);
        }
    }

    private void clearTakeState() {
        pendingUri = null;
        displayName = null;
        cameraId = null;
        activeCameraCharacteristics = null;
        activeStreamMap = null;
        encoderSizes = Collections.emptyList();
        sizeIndex = 0;
        targetFpsRange = null;
        state = STATE_IDLE;
        previewInSession = false;
        previewFallbackUsed = false;
    }

    private void onPreviewImage(ImageReader reader) {
        Image image = null;
        try {
            if (reader != imageReader) return;
            image = reader.acquireLatestImage();
            if (image == null) return;
            if (!previewEnabled || closed.get() || state != STATE_RECORDING) return;
            final long currentGeneration = generation;
            long now = SystemClock.elapsedRealtime();
            if (now - lastPreviewTimeMs < PREVIEW_INTERVAL_MS) return;
            lastPreviewTimeMs = now;
            final String jpeg = encodePreview(image);
            if (jpeg == null || jpeg.isEmpty()) return;
            if (!previewEnabled || closed.get() || state != STATE_RECORDING
                || generation != currentGeneration) return;
            final int rotation = rotationDegrees;
            final boolean front = frontFacing;
            pendingPreviewFrame.set(new PreviewFrame(jpeg, rotation, front, currentGeneration));
            schedulePreviewDelivery();
        } catch (RuntimeException ignored) {
            // Preview is best-effort; an image conversion failure must not interrupt recording.
        } finally {
            if (image != null) image.close();
        }
    }

    private String encodePreview(Image image) {
        int width = image.getWidth();
        int height = image.getHeight();
        if ((width & 1) != 0 || (height & 1) != 0 || image.getPlanes().length < 3) return null;
        long requiredBytes = (long) width * height * 3 / 2;
        if (requiredBytes <= 0 || requiredBytes > Integer.MAX_VALUE) return null;
        Image.Plane[] planes = image.getPlanes();
        ByteBuffer yBuffer = planes[0].getBuffer();
        ByteBuffer uBuffer = planes[1].getBuffer();
        ByteBuffer vBuffer = planes[2].getBuffer();
        int yRowStride = planes[0].getRowStride();
        int yPixelStride = planes[0].getPixelStride();
        int uRowStride = planes[1].getRowStride();
        int uPixelStride = planes[1].getPixelStride();
        int vRowStride = planes[2].getRowStride();
        int vPixelStride = planes[2].getPixelStride();
        int nv21Length = (int) requiredBytes;
        if (previewNv21Buffer == null || previewNv21Buffer.length != nv21Length) {
            previewNv21Buffer = new byte[nv21Length];
        }
        byte[] nv21 = previewNv21Buffer;
        int out = 0;
        for (int row = 0; row < height; row++) {
            int sourceRow = row * yRowStride;
            for (int col = 0; col < width; col++) {
                nv21[out++] = yBuffer.get(sourceRow + col * yPixelStride);
            }
        }
        for (int row = 0; row < height / 2; row++) {
            int vRow = row * vRowStride;
            int uRow = row * uRowStride;
            for (int col = 0; col < width / 2; col++) {
                nv21[out++] = vBuffer.get(vRow + col * vPixelStride);
                nv21[out++] = uBuffer.get(uRow + col * uPixelStride);
            }
        }
        previewJpegBytes.reset();
        YuvImage yuv = new YuvImage(nv21, ImageFormat.NV21, width, height, null);
        if (!yuv.compressToJpeg(new Rect(0, 0, width, height), 52, previewJpegBytes)) return null;
        return Base64.encodeToString(previewJpegBytes.buffer(), 0, previewJpegBytes.size(), Base64.NO_WRAP);
    }

    private void schedulePreviewDelivery() {
        if (!previewDeliveryScheduled.compareAndSet(false, true)) return;
        if (!mainHandler.post(this::deliverPendingPreview)) {
            previewDeliveryScheduled.set(false);
            pendingPreviewFrame.set(null);
        }
    }

    private void deliverPendingPreview() {
        PreviewFrame frame = pendingPreviewFrame.getAndSet(null);
        try {
            if (frame != null && !closed.get() && previewEnabled && state == STATE_RECORDING
                && generation == frame.generation) {
                listener.onPreview(frame.jpeg, frame.rotationDegrees, frame.frontFacing);
            }
        } finally {
            previewDeliveryScheduled.set(false);
            if (pendingPreviewFrame.get() != null) schedulePreviewDelivery();
        }
    }

    private static final class PreviewFrame {
        final String jpeg;
        final int rotationDegrees;
        final boolean frontFacing;
        final long generation;

        PreviewFrame(String jpeg, int rotationDegrees, boolean frontFacing, long generation) {
            this.jpeg = jpeg;
            this.rotationDegrees = rotationDegrees;
            this.frontFacing = frontFacing;
            this.generation = generation;
        }
    }

    private static final class PreviewByteArrayOutputStream extends ByteArrayOutputStream {
        PreviewByteArrayOutputStream(int size) {
            super(size);
        }

        byte[] buffer() {
            return buf;
        }
    }

    private Uri createPendingVideo(String name) {
        ContentValues values = new ContentValues();
        values.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
        values.put(MediaStore.MediaColumns.MIME_TYPE, "video/mp4");
        values.put(MediaStore.MediaColumns.RELATIVE_PATH,
            Environment.DIRECTORY_MOVIES + "/Castcorder");
        values.put(MediaStore.MediaColumns.IS_PENDING, 1);
        return resolver.insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values);
    }

    private void deletePending(Uri uri) {
        if (uri == null) return;
        try { resolver.delete(uri, null, null); } catch (RuntimeException ignored) {}
    }

    private long querySize(Uri uri) {
        if (uri == null) return 0L;
        try (android.database.Cursor cursor = resolver.query(uri,
                new String[] { OpenableColumns.SIZE }, null, null, null)) {
            if (cursor != null && cursor.moveToFirst() && !cursor.isNull(0)) return cursor.getLong(0);
        } catch (RuntimeException ignored) {}
        return 0L;
    }

    private void postStarted(long currentGeneration, Uri uri, String name) {
        mainHandler.post(() -> {
            if (!closed.get() && generation == currentGeneration) listener.onStarted(uri, name);
        });
    }

    private void postStopped(long currentGeneration, Uri uri, String name, long sizeBytes) {
        mainHandler.post(() -> {
            if (!closed.get() && generation == currentGeneration) listener.onStopped(uri, name, sizeBytes);
        });
    }

    private void postError(long currentGeneration, String message) {
        mainHandler.post(() -> {
            if (!closed.get() && generation == currentGeneration) listener.onError(message);
        });
    }

    private boolean isStale(long currentGeneration) {
        return closed.get() || generation != currentGeneration;
    }

    private static String normalizeCodec(String codec) {
        return VIDEO_CODEC_HEVC.equalsIgnoreCase(codec == null ? "" : codec.trim())
            ? VIDEO_CODEC_HEVC : VIDEO_CODEC_H264;
    }

    private static String mimeForCodec(String codec) {
        return VIDEO_CODEC_HEVC.equals(codec) ? "video/hevc" : "video/avc";
    }

    private static int[] supportedBitrates(String mime) {
        boolean[] supported = new boolean[VIDEO_BITRATE_CHOICES_BPS.length];
        try {
            for (MediaCodecInfo codec : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
                if (!codec.isEncoder()) continue;
                if ("video/hevc".equalsIgnoreCase(mime) && !codec.isHardwareAccelerated()) continue;
                for (String type : codec.getSupportedTypes()) {
                    if (!mime.equalsIgnoreCase(type)) continue;
                    MediaCodecInfo.VideoCapabilities caps = codec.getCapabilitiesForType(type).getVideoCapabilities();
                    if (caps == null || !caps.areSizeAndRateSupported(TARGET_WIDTH, TARGET_HEIGHT, TARGET_FPS)) continue;
                    android.util.Range<Integer> range = caps.getBitrateRange();
                    for (int i = 0; i < VIDEO_BITRATE_CHOICES_BPS.length; i++) {
                        if (range.contains(VIDEO_BITRATE_CHOICES_BPS[i])) supported[i] = true;
                    }
                }
            }
        } catch (RuntimeException ignored) {
            // Keep only profiles reported by codecs; H.264 receives a conservative 4 Mbps
            // compatibility entry at the call site when vendor introspection is unavailable.
        }
        int count = 0;
        for (boolean value : supported) if (value) count++;
        int[] result = new int[count];
        int at = 0;
        for (int i = 0; i < supported.length; i++) {
            if (supported[i]) result[at++] = VIDEO_BITRATE_CHOICES_BPS[i];
        }
        return result;
    }

    private static int[] supportedFrameRates(
            StreamConfigurationMap streamMap, CameraCharacteristics characteristics, String mime) {
        if (streamMap == null || characteristics == null) return new int[0];
        Range<Integer>[] ranges = characteristics.get(CameraCharacteristics.CONTROL_AE_AVAILABLE_TARGET_FPS_RANGES);
        if (ranges == null || ranges.length == 0) return new int[0];

        List<Integer> candidates = new ArrayList<>();
        for (Range<Integer> range : ranges) {
            // An intermediate value in a variable AE range does not promise that frame rate.
            int fps = range.getUpper();
            if (fps > 0 && !candidates.contains(fps)) candidates.add(fps);
        }
        Collections.sort(candidates);

        Size[] sizes = streamMap.getOutputSizes(MediaRecorder.class);
        if (sizes == null || sizes.length == 0) return new int[0];
        List<Size> orderedSizes = new ArrayList<>(Arrays.asList(sizes));
        Collections.sort(orderedSizes, (left, right) -> Double.compare(sizeScore(left), sizeScore(right)));
        List<Integer> supported = new ArrayList<>();
        for (int fps : candidates) {
            for (Size size : orderedSizes) {
                long minFrameDurationNs;
                try {
                    minFrameDurationNs = streamMap.getOutputMinFrameDuration(MediaRecorder.class, size);
                } catch (RuntimeException ignored) {
                    continue;
                }
                long maxFrameDurationNs = (1_000_000_000L + fps - 1L) / fps;
                if (minFrameDurationNs > 0 && minFrameDurationNs > maxFrameDurationNs) continue;
                if (supportsVideoSizeAndRate(size, mime, fps)) {
                    supported.add(fps);
                    break;
                }
            }
        }
        return toIntArray(supported);
    }

    private static boolean supportsVideoSizeAndRate(Size size, String mime, int fps) {
        try {
            for (MediaCodecInfo codec : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
                if (!codec.isEncoder()) continue;
                if ("video/hevc".equalsIgnoreCase(mime) && !codec.isHardwareAccelerated()) continue;
                for (String type : codec.getSupportedTypes()) {
                    if (!mime.equalsIgnoreCase(type)) continue;
                    MediaCodecInfo.VideoCapabilities caps = codec.getCapabilitiesForType(type).getVideoCapabilities();
                    if (caps != null && caps.areSizeAndRateSupported(size.getWidth(), size.getHeight(), fps)) return true;
                }
            }
        } catch (RuntimeException ignored) {
            // Runtime capabilities can be incomplete; MediaRecorder.prepare() remains authoritative.
        }
        return false;
    }

    private static int[] toIntArray(List<Integer> values) {
        int[] result = new int[values == null ? 0 : values.size()];
        for (int i = 0; i < result.length; i++) result[i] = values.get(i);
        return result;
    }

    private static int closestFrameRate(int[] candidates, int requestedFps) {
        if (candidates == null || candidates.length == 0) return DEFAULT_FRAME_RATE_FPS;
        int requested = requestedFps > 0 ? requestedFps : DEFAULT_FRAME_RATE_FPS;
        int best = candidates[0];
        int bestDifference = Math.abs(best - requested);
        for (int candidate : candidates) {
            int difference = Math.abs(candidate - requested);
            if (difference < bestDifference) {
                best = candidate;
                bestDifference = difference;
            }
        }
        return best;
    }

    private static int closestBitrate(int[] candidates, int requestedBps) {
        if (candidates == null || candidates.length == 0) return DEFAULT_VIDEO_BITRATE_BPS;
        int requested = requestedBps > 0 ? requestedBps : DEFAULT_VIDEO_BITRATE_BPS;
        int best = candidates[0];
        long bestDifference = Math.abs((long) best - requested);
        for (int candidate : candidates) {
            long difference = Math.abs((long) candidate - requested);
            if (difference < bestDifference) {
                best = candidate;
                bestDifference = difference;
            }
        }
        return best;
    }

    private static JSONArray toJsonArray(int[] values) {
        JSONArray result = new JSONArray();
        if (values != null) for (int value : values) result.put(value);
        return result;
    }

    private static String cameraLabel(String id, String facing) {
        if ("front".equals(facing)) return "Front camera";
        if ("rear".equals(facing)) return "Rear camera";
        if ("external".equals(facing)) return "External camera";
        return "Camera " + id;
    }

    private static String microphoneLabel(AudioDeviceInfo device) {
        String product = microphoneProductName(device);
        String route = microphoneRouteLabel(device.getType());
        return product.isEmpty() ? route : product + " · " + route;
    }

    private static String microphoneProductName(AudioDeviceInfo device) {
        CharSequence name = device.getProductName();
        return name == null ? "" : name.toString().trim();
    }

    private static String microphoneRouteLabel(int type) {
        switch (type) {
            case AudioDeviceInfo.TYPE_BUILTIN_MIC:
                return "Built-in microphone";
            case AudioDeviceInfo.TYPE_WIRED_HEADSET:
                return "Wired headset microphone";
            case AudioDeviceInfo.TYPE_BLUETOOTH_SCO:
                return "Bluetooth headset microphone";
            case AudioDeviceInfo.TYPE_BLE_HEADSET:
                return "Bluetooth LE headset microphone";
            case AudioDeviceInfo.TYPE_USB_HEADSET:
                return "USB headset microphone";
            case AudioDeviceInfo.TYPE_USB_DEVICE:
            case AudioDeviceInfo.TYPE_USB_ACCESSORY:
                return "USB microphone";
            case AudioDeviceInfo.TYPE_WIRED_HEADPHONES:
                return "Wired audio input";
            case AudioDeviceInfo.TYPE_LINE_ANALOG:
            case AudioDeviceInfo.TYPE_LINE_DIGITAL:
            case AudioDeviceInfo.TYPE_AUX_LINE:
                return "Line input";
            case AudioDeviceInfo.TYPE_TELEPHONY:
                return "Telephony input";
            case AudioDeviceInfo.TYPE_REMOTE_SUBMIX:
                return "Remote audio input";
            case AudioDeviceInfo.TYPE_FM:
            case AudioDeviceInfo.TYPE_FM_TUNER:
                return "FM tuner input";
            case AudioDeviceInfo.TYPE_TV_TUNER:
                return "TV tuner input";
            case AudioDeviceInfo.TYPE_IP:
                return "Network audio input";
            case AudioDeviceInfo.TYPE_BUS:
                return "Bus audio input";
            case AudioDeviceInfo.TYPE_HEARING_AID:
                return "Hearing aid microphone";
            default:
                return "Input device";
        }
    }

    static AudioDeviceInfo findInputDevice(Context context, int deviceId) {
        if (deviceId < 0) return null;
        AudioManager manager = context.getSystemService(AudioManager.class);
        if (manager == null) return null;
        try {
            for (AudioDeviceInfo device : manager.getDevices(AudioManager.GET_DEVICES_INPUTS)) {
                if (device.getId() == deviceId) return device;
            }
        } catch (RuntimeException ignored) {
            // A stale or disconnected input selection falls back to Android's default route.
        }
        return null;
    }

    private Rect cropRegion() {
        if (activeCameraCharacteristics == null) return null;
        Rect activeArray = activeCameraCharacteristics.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE);
        if (activeArray == null) return null;
        int width = Math.max(1, Math.round(activeArray.width() / activeZoomRatio));
        int height = Math.max(1, Math.round(activeArray.height() / activeZoomRatio));
        int left = activeArray.centerX() - width / 2;
        int top = activeArray.centerY() - height / 2;
        return new Rect(left, top, left + width, top + height);
    }

    private boolean supportsVideoSize(Size size, String mime, int fps) {
        try {
            if (activeStreamMap != null) {
                long minFrameDurationNs = activeStreamMap.getOutputMinFrameDuration(MediaRecorder.class, size);
                long maxFrameDurationNs = (1_000_000_000L + fps - 1L) / fps;
                if (minFrameDurationNs > 0 && minFrameDurationNs > maxFrameDurationNs) return false;
            }
            for (MediaCodecInfo codec : new MediaCodecList(MediaCodecList.REGULAR_CODECS).getCodecInfos()) {
                if (!codec.isEncoder()) continue;
                if ("video/hevc".equalsIgnoreCase(mime) && !codec.isHardwareAccelerated()) continue;
                for (String type : codec.getSupportedTypes()) {
                    if (!mime.equalsIgnoreCase(type)) continue;
                    MediaCodecInfo.VideoCapabilities caps = codec.getCapabilitiesForType(type).getVideoCapabilities();
                    if (caps != null && caps.areSizeAndRateSupported(size.getWidth(), size.getHeight(), fps)) return true;
                }
            }
        } catch (RuntimeException ignored) {
            // MediaRecorder.prepare() is the authoritative compatibility check on vendor codecs.
        }
        return false;
    }

    private static double sizeScore(Size size) {
        double width = size.getWidth();
        double height = size.getHeight();
        double area = width * height;
        double targetArea = (double) TARGET_WIDTH * TARGET_HEIGHT;
        double aspectError = Math.abs((width / height) - (TARGET_WIDTH / (double) TARGET_HEIGHT));
        double areaError = Math.abs(Math.log(Math.max(1.0, area) / targetArea));
        // Prefer close-to-16:9 modes, then a mode near 720p. A 1080p mode is retained as a
        // fallback when that is the only encoder-supported size.
        double oversizePenalty = area > targetArea ? 2.0 * Math.log(area / targetArea) : 0.0;
        return aspectError * 4.0 + areaError + oversizePenalty;
    }

    private static Size choosePreviewSize(Size[] sizes) {
        if (sizes == null || sizes.length == 0) return null;
        List<Size> candidates = new ArrayList<>(Arrays.asList(sizes));
        Collections.sort(candidates, (left, right) -> Double.compare(previewScore(left), previewScore(right)));
        return candidates.get(0);
    }

    private static double previewScore(Size size) {
        double aspectError = Math.abs((size.getWidth() / (double) size.getHeight()) - 4.0 / 3.0);
        double areaError = Math.abs((size.getWidth() * (double) size.getHeight()) - PREVIEW_WIDTH * PREVIEW_HEIGHT);
        // The dimension penalty keeps preview bounded even when 320x240 is unavailable.
        double oversize = Math.max(0, size.getWidth() - 640) + Math.max(0, size.getHeight() - 480);
        return aspectError * 100_000.0 + areaError + oversize * 100_000.0;
    }

    private static Range<Integer> selectFpsRange(Range<Integer>[] ranges, int requestedFps) {
        if (ranges == null || ranges.length == 0) return null;
        Range<Integer> bestContaining = null;
        for (Range<Integer> range : ranges) {
            if (range.getLower() == requestedFps && range.getUpper() == requestedFps) return range;
            if (range.getLower() <= requestedFps && range.getUpper() >= requestedFps
                && (bestContaining == null
                    || range.getUpper() - range.getLower() < bestContaining.getUpper() - bestContaining.getLower())) {
                bestContaining = range;
            }
        }
        if (bestContaining != null) return bestContaining;
        Range<Integer> best = null;
        long bestDistance = Long.MAX_VALUE;
        for (Range<Integer> range : ranges) {
            long distance = requestedFps < range.getLower()
                ? (long) range.getLower() - requestedFps
                : requestedFps > range.getUpper() ? (long) requestedFps - range.getUpper() : 0L;
            if (best == null || distance < bestDistance
                || (distance == bestDistance
                    && range.getUpper() - range.getLower() < best.getUpper() - best.getLower())) {
                best = range;
                bestDistance = distance;
            }
        }
        return best;
    }

    private int currentDisplayRotation() {
        try {
            WindowManager manager = appContext.getSystemService(WindowManager.class);
            Display display = manager == null ? null : manager.getDefaultDisplay();
            if (display == null) return 0;
            switch (display.getRotation()) {
                case Surface.ROTATION_90: return 90;
                case Surface.ROTATION_180: return 180;
                case Surface.ROTATION_270: return 270;
                case Surface.ROTATION_0:
                default: return 0;
            }
        } catch (RuntimeException ignored) {
            return 0;
        }
    }

    private static int calculateRotation(int sensor, boolean front, int deviceRotation) {
        int device = front ? -deviceRotation : deviceRotation;
        return normalizeRotation(sensor + device);
    }

    private static int normalizeRotation(int degrees) {
        int result = degrees % 360;
        return result < 0 ? result + 360 : result;
    }

    private static String makeDisplayName(String requested) {
        String base = requested == null ? "" : requested.trim();
        if (base.isEmpty()) {
            base = "Castcorder-" + new SimpleDateFormat("yyyyMMdd-HHmmss", Locale.US).format(new Date());
        }
        base = base.replaceAll("[^\\p{L}\\p{N}._ -]", "_").trim();
        while (base.startsWith(".")) base = base.substring(1);
        if (base.isEmpty()) base = "Castcorder-recording";
        if (base.toLowerCase(Locale.ROOT).endsWith(".mp4")) base = base.substring(0, base.length() - 4);
        if (base.length() > 90) base = base.substring(0, 90).trim();
        return base + ".mp4";
    }

    private static String errorMessage(String prefix, Throwable error) {
        String detail = error == null ? null : error.getMessage();
        if (detail == null || detail.trim().isEmpty()) return prefix;
        // Avoid exposing local paths from provider/codec exceptions in user-facing UI.
        String safe = detail.replaceAll("(?:/[^\\s:]+)+", "<path>").trim();
        if (safe.length() > 180) safe = safe.substring(0, 180);
        return prefix + " " + safe;
    }
}
