package com.bayfitt.castcorder;

import android.Manifest;
import android.app.Activity;
import android.app.PictureInPictureParams;
import android.content.ContentUris;
import android.content.Context;
import android.content.Intent;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageManager;
import android.content.res.Configuration;
import android.database.Cursor;
import android.graphics.Rect;
import android.net.ConnectivityManager;
import android.net.LinkAddress;
import android.net.LinkProperties;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.ResultReceiver;
import android.provider.MediaStore;
import android.system.ErrnoException;
import android.system.Os;
import android.util.Base64;
import android.util.Rational;
import android.view.Window;
import android.view.WindowManager;
import android.webkit.ConsoleMessage;
import android.webkit.CookieManager;
import android.webkit.PermissionRequest;
import android.webkit.SslErrorHandler;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.net.http.SslError;

import org.json.JSONException;
import org.json.JSONArray;
import org.json.JSONObject;

import java.io.ByteArrayInputStream;
import java.io.File;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.net.NetworkInterface;
import java.net.UnknownHostException;
import java.util.ArrayList;
import java.util.Collections;
import java.util.Comparator;
import java.util.Enumeration;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.Set;
import java.util.UUID;
import java.util.concurrent.ArrayBlockingQueue;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.RejectedExecutionException;
import java.util.concurrent.ThreadPoolExecutor;
import java.util.concurrent.TimeUnit;

/** Android shell for Castcorder's bundled, offline room client. */
public final class MainActivity extends Activity {
    private static final String APP_ASSET_HOST = "appassets.androidplatform.net";
    private static final String APP_ORIGIN = "https://" + APP_ASSET_HOST;
    private static final String APP_ENTRY = APP_ORIGIN + "/assets/index.html";
    private static final int REQUEST_CAPTURE_PERMISSIONS = 2411;
    private static final int MAX_EXPORT_CHUNK_BYTES = 4 * 1024 * 1024;
    private static final String MIME_HTML = "text/html";

    private static final boolean NATIVE_AVAILABLE;

    static {
        boolean loaded;
        try {
            System.loadLibrary("castcorder_native");
            loaded = true;
        } catch (UnsatisfiedLinkError error) {
            loaded = false;
        }
        NATIVE_AVAILABLE = loaded;
    }

    /** Rust JNI entry point. The native crate owns host, join, signalling, take and leave. */
    public static native String nativeControl(String json);

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final ThreadPoolExecutor roomControlExecutor =
        new ThreadPoolExecutor(1, 1, 0, TimeUnit.MILLISECONDS, new ArrayBlockingQueue<>(32));
    private final Map<String, PendingExport> exports = new ConcurrentHashMap<>();
    private final List<PendingCapturePermission> pendingCapturePermissions = new ArrayList<>();
    private WebView webView;
    private UpdateNativeBridge updateBridge;
    private volatile boolean trustedPageCommitted;
    private volatile boolean controlLabelsVisible = true;
    private final RecordingPlayer recordingPlayer = new RecordingPlayer(this);
    private boolean capturePermissionPromptOpen;
    private boolean pendingCaptureCheck;
    private boolean pendingNativeAudioPermission;
    private String pendingNativeAudioName;
    private String pendingNativeAudioSettings;
    private Network savedProcessNetwork;
    private Network roomProcessNetwork;
    private boolean roomNetworkBindingActive;
    private boolean captureServiceRunning;
    private volatile boolean roomActive;
    private volatile boolean roomTakeRecording;
    private volatile boolean nativeSoloRecording;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        configureWindow();
        createWebView();
        nativeSoloRecording = CaptureService.hasSoloCapture();
        CaptureService.attachActivity(this);
        refreshKeepScreenOn();
    }

    @Override
    protected void onResume() {
        super.onResume();
        CaptureService.showPreview(true);
        nativeSoloRecording = CaptureService.hasSoloCapture();
        refreshKeepScreenOn();
    }

    @Override
    protected void onStop() {
        if (!isInPictureInPictureMode()) CaptureService.showPreview(false);
        super.onStop();
    }

    private void configureWindow() {
        Window window = getWindow();
        window.setStatusBarColor(getColor(R.color.castcorder_background));
        window.setNavigationBarColor(getColor(R.color.castcorder_background));
        window.addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
        if (Build.VERSION.SDK_INT >= 29) {
            window.setStatusBarContrastEnforced(false);
            window.setNavigationBarContrastEnforced(false);
        }
    }

    private void createWebView() {
        WebView view = new WebView(this);
        if ((getApplicationInfo().flags & ApplicationInfo.FLAG_DEBUGGABLE) != 0) {
            WebView.setWebContentsDebuggingEnabled(true);
        }
        view.setBackgroundColor(getColor(R.color.castcorder_background));
        view.setFocusable(true);
        view.setFocusableInTouchMode(true);
        WebSettings settings = view.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(false);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setAllowFileAccessFromFileURLs(false);
        settings.setAllowUniversalAccessFromFileURLs(false);
        settings.setJavaScriptCanOpenWindowsAutomatically(false);
        settings.setSupportMultipleWindows(false);
        settings.setMediaPlaybackRequiresUserGesture(false);
        settings.setMixedContentMode(WebSettings.MIXED_CONTENT_NEVER_ALLOW);
        settings.setCacheMode(WebSettings.LOAD_NO_CACHE);
        if (Build.VERSION.SDK_INT >= 26) {
            settings.setSafeBrowsingEnabled(true);
        }
        if (Build.VERSION.SDK_INT >= 33) {
            settings.setAlgorithmicDarkeningAllowed(false);
        }

        view.addJavascriptInterface(new RoomNativeBridge(), "RoomNative");
        updateBridge = new UpdateNativeBridge(this, view, () -> trustedPageCommitted);
        view.addJavascriptInterface(updateBridge, "UpdateNative");
        CookieManager cookieManager = CookieManager.getInstance();
        cookieManager.setAcceptCookie(false);
        cookieManager.setAcceptThirdPartyCookies(view, false);
        view.setWebViewClient(new BundledOnlyWebViewClient());
        view.setWebChromeClient(new CapturePermissionChromeClient());
        webView = view;
        setContentView(view);
        view.loadUrl(APP_ENTRY);
    }

    @Override
    public void onBackPressed() {
        if (hasTrustedPage()) {
            webView.evaluateJavascript(
                "window.castcorderCloseMediaOverlay?.() === true || window.castcorderExitStage?.() === true",
                handled -> {
                    if (!"true".equals(handled) && !isFinishing()) leaveOrBackground();
                });
            return;
        }
        leaveOrBackground();
    }

    private void leaveOrBackground() {
        if (hasTrustedPage() && webView.canGoBack()) {
            webView.goBack();
        } else if (captureServiceRunning || CaptureService.hasSoloCapture()) {
            if (!captureServiceRunning || !tryPictureInPicture()) moveTaskToBack(true);
        } else {
            super.onBackPressed();
        }
    }

    @Override
    protected void onUserLeaveHint() {
        super.onUserLeaveHint();
        if (Build.VERSION.SDK_INT < 31 && captureServiceRunning) tryPictureInPicture();
    }

    private boolean canPictureInPicture() {
        return getPackageManager().hasSystemFeature(PackageManager.FEATURE_PICTURE_IN_PICTURE);
    }

    private PictureInPictureParams pictureInPictureParams() {
        PictureInPictureParams.Builder params = new PictureInPictureParams.Builder().setAspectRatio(new Rational(16, 9));
        Rect source = new Rect();
        if (webView != null && webView.getGlobalVisibleRect(source)) params.setSourceRectHint(source);
        if (Build.VERSION.SDK_INT >= 31) {
            params.setAutoEnterEnabled(captureServiceRunning && !CaptureService.hasSoloCapture());
        }
        return params.build();
    }

    private boolean tryPictureInPicture() {
        if (!canPictureInPicture() || !hasTrustedPage()) return false;
        try {
            return isInPictureInPictureMode() || enterPictureInPictureMode(pictureInPictureParams());
        } catch (IllegalStateException | IllegalArgumentException rejected) {
            return false;
        }
    }

    private void refreshPictureInPictureParams() {
        if (Build.VERSION.SDK_INT >= 31 && canPictureInPicture() && !isFinishing() && !isDestroyed()) {
            setPictureInPictureParams(pictureInPictureParams());
        }
    }

    @Override
    public void onPictureInPictureModeChanged(boolean active, Configuration configuration) {
        super.onPictureInPictureModeChanged(active, configuration);
        if (active) CaptureService.showPreview(true);
        if (hasTrustedPage()) {
            webView.evaluateJavascript("window.castcorderPictureInPictureChanged?.(" + active + ")", null);
        }
    }

    @Override
    protected void onDestroy() {
        trustedPageCommitted = false;
        recordingPlayer.close();
        CaptureService.detachActivity(this);
        if (!CaptureService.hasSoloCapture()) stopCaptureService();
        roomControlExecutor.shutdownNow();
        ArrayList<PendingExport> pendingExports = new ArrayList<>(exports.values());
        exports.clear();
        for (PendingExport export : pendingExports) {
            synchronized (export) {
                closeQuietly(export.stream);
            }
            getContentResolver().delete(export.uri, null, null);
        }
        if (webView != null) {
            webView.removeJavascriptInterface("RoomNative");
            webView.stopLoading();
            webView.destroy();
            webView = null;
        }
        restoreRoomNetworkBinding();
        getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
        super.onDestroy();
    }

    private LanAddress configureHostNetwork(JSONObject request) throws JSONException, LanAddressException {
        String requestedIp = request.optString("ip", "").trim();
        int requestedPrefix = request.optInt("prefix", -1);
        if (requestedPrefix < -1 || requestedPrefix == 0 || requestedPrefix > 32) {
            throw new LanAddressException("The host network prefix must be between /1 and /32.");
        }
        LanAddress selected = findLanAddress(requestedIp);
        if (requestedIp.isEmpty() || requestedPrefix < 0) {
            if (selected == null) {
                throw new LanAddressException(
                    "No private Wi-Fi/Ethernet IPv4 address is available. Connect this phone and the other phones to the same Wi-Fi network, or enable the phone's hotspot first."
                );
            }
        }

        if (requestedIp.isEmpty()) {
            requestedIp = selected.address;
            request.put("ip", requestedIp);
        }
        if (requestedPrefix < 0) {
            if (selected == null || !requestedIp.equals(selected.address)) {
                throw new LanAddressException("Could not find this phone's network prefix for " + requestedIp + ". Supply the LAN prefix or leave both ip and prefix empty for automatic selection.");
            }
            if (selected.prefix < 1 || selected.prefix > 32) {
                throw new LanAddressException("Android could not determine a usable LAN prefix for " + requestedIp + ". Supply the prefix explicitly or reconnect to the room Wi-Fi/hotspot.");
            }
            requestedPrefix = selected.prefix;
            request.put("prefix", requestedPrefix);
        }
        request.put("_androidLocalInterface", new JSONObject()
            .put("ipv4", requestedIp)
            .put("prefix", requestedPrefix)
            .put("interface", selected == null ? JSONObject.NULL : selected.interfaceName));
        return selected;
    }

    private LanAddress findLanAddress(String requiredAddress) {
        ArrayList<LanAddress> candidates = new ArrayList<>();
        try {
            ConnectivityManager manager = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
            if (manager != null) {
                Network active = manager.getActiveNetwork();
                for (Network network : manager.getAllNetworks()) {
                    NetworkCapabilities capabilities = manager.getNetworkCapabilities(network);
                    LinkProperties properties = manager.getLinkProperties(network);
                    if (properties == null) {
                        continue;
                    }
                    boolean wifi = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI);
                    boolean ethernet = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET);
                    boolean cellular = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR);
                    boolean vpn = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN);
                    boolean hasInternet = capabilities != null && capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
                    if (vpn || cellular || (!wifi && !ethernet)) {
                        continue;
                    }
                    String interfaceName = properties.getInterfaceName();
                    String lowerName = interfaceName == null ? "" : interfaceName.toLowerCase(Locale.ROOT);
                    boolean hotspot = isHotspotInterfaceName(lowerName);
                    for (LinkAddress linkAddress : properties.getLinkAddresses()) {
                        InetAddress address = linkAddress.getAddress();
                        if (address instanceof Inet4Address && isRfc1918(address.getAddress())) {
                            String text = address.getHostAddress();
                            if (requiredAddress.isEmpty() || requiredAddress.equals(text)) {
                                int score = (wifi ? 100 : 50) + (!hasInternet ? 20 : 0) + (network.equals(active) ? 5 : 0) + (hotspot ? 200 : 0);
                                candidates.add(new LanAddress(text, linkAddress.getPrefixLength(), interfaceName, network, score));
                            }
                        }
                    }
                }
            }
        } catch (RuntimeException ignored) {
            // Fall through to an interface scan. Android may not expose all local-only networks.
        }

        // A phone acting as a hotspot can expose ap*/wlan* interfaces even when the
        // system's active default network is cellular or a local-only Wi-Fi network.
        try {
            Enumeration<NetworkInterface> interfaces = NetworkInterface.getNetworkInterfaces();
            if (interfaces != null) {
                for (NetworkInterface networkInterface : Collections.list(interfaces)) {
                    if (!networkInterface.isUp() || networkInterface.isLoopback()) {
                        continue;
                    }
                    String name = networkInterface.getName();
                    String lowerName = name.toLowerCase(Locale.ROOT);
                    boolean wifiName = lowerName.startsWith("wlan") || lowerName.startsWith("ap") || lowerName.startsWith("swlan") || lowerName.startsWith("softap") || lowerName.startsWith("hotspot");
                    boolean ethernetName = lowerName.startsWith("eth") || lowerName.startsWith("en") || lowerName.startsWith("usb");
                    if (!wifiName && !ethernetName) {
                        continue;
                    }
                    for (java.net.InterfaceAddress interfaceAddress : networkInterface.getInterfaceAddresses()) {
                        InetAddress address = interfaceAddress.getAddress();
                        if (address instanceof Inet4Address && isRfc1918(address.getAddress())) {
                            String text = address.getHostAddress();
                            if (requiredAddress.isEmpty() || requiredAddress.equals(text)) {
                                int score = (wifiName ? 100 : 50) + 10 + (isHotspotInterfaceName(lowerName) ? 200 : 0);
                                candidates.add(new LanAddress(text, interfaceAddress.getNetworkPrefixLength(), name, findNetworkForInterface(name), score));
                            }
                        }
                    }
                }
            }
        } catch (IOException | SecurityException ignored) {
            // No enumerated interface; the caller gets an actionable error.
        }

        candidates.sort(Comparator.comparingInt((LanAddress address) -> address.score).reversed());
        return candidates.isEmpty() ? null : candidates.get(0);
    }

    private static boolean isHotspotInterfaceName(String name) {
        return name.startsWith("ap") || name.startsWith("swlan") || name.startsWith("wlan1") || name.startsWith("softap") || name.startsWith("hotspot");
    }

    private Network findNetworkForInterface(String interfaceName) {
        if (interfaceName == null || interfaceName.isEmpty()) {
            return null;
        }
        try {
            ConnectivityManager manager = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
            if (manager != null) {
                for (Network network : manager.getAllNetworks()) {
                    LinkProperties properties = manager.getLinkProperties(network);
                    if (properties != null && interfaceName.equals(properties.getInterfaceName())) {
                        return network;
                    }
                }
            }
        } catch (RuntimeException ignored) {
            // The interface can still be used by the native listener without a Network handle.
        }
        return null;
    }

    private LanAddress findLanNetworkForPeer(String peerIp) throws LanAddressException {
        Inet4Address peer = parseIpv4(peerIp);
        if (peer == null || !isRfc1918(peer.getAddress())) {
            throw new LanAddressException("The invite does not contain a private IPv4 address for direct local networking.");
        }

        ArrayList<LanAddress> candidates = new ArrayList<>();
        try {
            ConnectivityManager manager = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
            if (manager != null) {
                Network active = manager.getActiveNetwork();
                for (Network network : manager.getAllNetworks()) {
                    NetworkCapabilities capabilities = manager.getNetworkCapabilities(network);
                    LinkProperties properties = manager.getLinkProperties(network);
                    if (properties == null) {
                        continue;
                    }
                    boolean wifi = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_WIFI);
                    boolean ethernet = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET);
                    boolean cellular = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR);
                    boolean vpn = capabilities != null && capabilities.hasTransport(NetworkCapabilities.TRANSPORT_VPN);
                    boolean hasInternet = capabilities != null && capabilities.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET);
                    if (vpn || cellular || (!wifi && !ethernet)) {
                        continue;
                    }
                    String interfaceName = properties.getInterfaceName();
                    String lowerName = interfaceName == null ? "" : interfaceName.toLowerCase(Locale.ROOT);
                    for (LinkAddress linkAddress : properties.getLinkAddresses()) {
                        InetAddress local = linkAddress.getAddress();
                        int prefix = linkAddress.getPrefixLength();
                        if (local instanceof Inet4Address && isRfc1918(local.getAddress()) && prefix > 0 && sameSubnet(local.getAddress(), peer.getAddress(), prefix)) {
                            int score = (wifi ? 100 : 50) + (!hasInternet ? 20 : 0) + (network.equals(active) ? 5 : 0) + (isHotspotInterfaceName(lowerName) ? 200 : 0);
                            candidates.add(new LanAddress(local.getHostAddress(), prefix, interfaceName, network, score));
                        }
                    }
                }
            }
        } catch (RuntimeException ignored) {
            // If Android does not expose a matching Wi-Fi/Ethernet network, report it below.
        }
        candidates.sort(Comparator.comparingInt((LanAddress address) -> address.score).reversed());
        return candidates.isEmpty() ? null : candidates.get(0);
    }

    private static Inet4Address parseIpv4(String value) {
        if (value == null) {
            return null;
        }
        String[] octets = value.trim().split("\\.", -1);
        if (octets.length != 4) {
            return null;
        }
        byte[] bytes = new byte[4];
        try {
            for (int i = 0; i < 4; i++) {
                if (octets[i].isEmpty() || octets[i].length() > 3) {
                    return null;
                }
                int part = Integer.parseInt(octets[i]);
                if (part < 0 || part > 255) {
                    return null;
                }
                bytes[i] = (byte) part;
            }
            return (Inet4Address) InetAddress.getByAddress(bytes);
        } catch (NumberFormatException | UnknownHostException ignored) {
            return null;
        }
    }

    private static boolean sameSubnet(byte[] first, byte[] second, int prefixLength) {
        if (first.length != 4 || second.length != 4 || prefixLength < 0 || prefixLength > 32) {
            return false;
        }
        int fullBytes = prefixLength / 8;
        for (int i = 0; i < fullBytes; i++) {
            if (first[i] != second[i]) {
                return false;
            }
        }
        int remainingBits = prefixLength % 8;
        if (remainingBits == 0) {
            return true;
        }
        int mask = 0xff << (8 - remainingBits);
        return ((first[fullBytes] & 0xff) & mask) == ((second[fullBytes] & 0xff) & mask);
    }

    private NetworkBindingChange bindRoomProcessNetwork(Network target) throws LanAddressException {
        if (target == null) {
            return NetworkBindingChange.unchanged(roomProcessNetwork, roomNetworkBindingActive);
        }
        ConnectivityManager manager = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
        if (manager == null) {
            throw new LanAddressException("Android networking is unavailable; reconnect to the room Wi-Fi or hotspot and try again.");
        }
        Network currentBound = manager.getBoundNetworkForProcess();
        Network active = manager.getActiveNetwork();
        boolean needsBind = currentBound != null ? !currentBound.equals(target) : !target.equals(active);
        if (!needsBind) {
            return new NetworkBindingChange(currentBound, roomProcessNetwork, roomNetworkBindingActive, false);
        }

        Network previousRoomNetwork = roomProcessNetwork;
        boolean hadRoomBinding = roomNetworkBindingActive;
        if (!hadRoomBinding) {
            savedProcessNetwork = currentBound;
            roomNetworkBindingActive = true;
        }
        if (!manager.bindProcessToNetwork(target)) {
            if (!hadRoomBinding) {
                savedProcessNetwork = null;
                roomNetworkBindingActive = false;
            }
            throw new LanAddressException("Android could not select the Wi-Fi/hotspot network for this room. Reconnect to the host network and retry.");
        }
        roomProcessNetwork = target;
        return new NetworkBindingChange(currentBound, previousRoomNetwork, hadRoomBinding, true);
    }

    private void restoreOperationNetwork(NetworkBindingChange change) {
        if (change == null || !change.changed) {
            return;
        }
        ConnectivityManager manager = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
        if (manager != null) {
            boolean restored = manager.bindProcessToNetwork(change.previousBoundNetwork);
            if (!restored && change.previousBoundNetwork != null) {
                manager.bindProcessToNetwork(null);
            }
        }
        roomProcessNetwork = change.previousRoomNetwork;
        roomNetworkBindingActive = change.hadRoomBinding;
        if (!change.hadRoomBinding) {
            savedProcessNetwork = null;
        }
    }

    private void restoreRoomNetworkBinding() {
        if (!roomNetworkBindingActive) {
            return;
        }
        ConnectivityManager manager = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
        if (manager != null) {
            boolean restored = manager.bindProcessToNetwork(savedProcessNetwork);
            if (!restored && savedProcessNetwork != null) {
                restored = manager.bindProcessToNetwork(null);
            }
            if (!restored) {
                return;
            }
        }
        savedProcessNetwork = null;
        roomProcessNetwork = null;
        roomNetworkBindingActive = false;
    }

    private void refreshKeepScreenOn() {
        mainHandler.post(() -> {
            boolean shouldKeepScreenOn = roomActive || roomTakeRecording || captureServiceRunning
                || (nativeSoloRecording && !CaptureService.isAudioSoloCapture());
            if (shouldKeepScreenOn) {
                getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            } else {
                getWindow().clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);
            }
        });
    }

    private void markRoomLeft() {
        roomActive = false;
        roomTakeRecording = false;
        CaptureService.setRoomActive(false);
        refreshKeepScreenOn();
    }

    private static boolean isRfc1918(byte[] bytes) {
        if (bytes.length != 4) {
            return false;
        }
        int a = bytes[0] & 0xff;
        int b = bytes[1] & 0xff;
        return a == 10 || (a == 172 && b >= 16 && b <= 31) || (a == 192 && b == 168);
    }

    private String dispatchRoomControl(String json) {
        if (!NATIVE_AVAILABLE) {
            return errorJson("The bundled Rust room library is missing for this device architecture.", null);
        }

        JSONObject request;
        String operation = "";
        JSONObject localInterface = null;
        NetworkBindingChange bindingChange = null;
        try {
            request = new JSONObject(json);
            operation = request.optString("op", "");
            request.remove("_torDirectory");
            if ("host".equals(operation) && !request.optBoolean("online", false)) {
                LanAddress selected = configureHostNetwork(request);
                localInterface = request.optJSONObject("_androidLocalInterface");
                request.remove("_androidLocalInterface");
                if (selected != null) {
                    bindingChange = bindRoomProcessNetwork(selected.network);
                }
            } else if ("host".equals(operation)) {
                setRoomTorDirectory(request);
            } else if ("join".equals(operation)) {
                String invite = request.optString("invite", "");
                String inspected = nativeControl(new JSONObject().put("op", "inspect_invite").put("invite", invite).toString());
                JSONObject inviteDetails = new JSONObject(inspected);
                if (!inviteDetails.optBoolean("ok", false)) {
                    return inviteDetails.toString();
                }
                if (!inviteDetails.optBoolean("online", false)) {
                    LanAddress route = findLanNetworkForPeer(inviteDetails.optString("ip", ""));
                    if (route == null) {
                        throw new LanAddressException("No connected Wi-Fi or hotspot subnet matches the host. Join the host phone's Wi-Fi/hotspot, then retry the invite.");
                    }
                    bindingChange = bindRoomProcessNetwork(route.network);
                } else {
                    setRoomTorDirectory(request);
                }
            }
        } catch (LanAddressException error) {
            restoreOperationNetwork(bindingChange);
            return errorJson(error.getMessage(), localInterface);
        } catch (JSONException error) {
            restoreOperationNetwork(bindingChange);
            return errorJson("Invalid room request: " + error.getMessage(), null);
        } catch (RuntimeException | UnsatisfiedLinkError error) {
            restoreOperationNetwork(bindingChange);
            return errorJson("Could not select or inspect the local room network: " + error.getMessage(), localInterface);
        }

        String result;
        try {
            result = nativeControl(request.toString());
        } catch (UnsatisfiedLinkError | RuntimeException error) {
            restoreOperationNetwork(bindingChange);
            if ("leave".equals(operation)) {
                restoreRoomNetworkBinding();
                mainHandler.post(this::stopHostService);
                markRoomLeft();
            }
            return errorJson("Rust room control failed: " + error.getMessage(), localInterface);
        }

        JSONObject response;
        try {
            response = new JSONObject(result);
            if (localInterface != null) {
                response.put("localInterface", localInterface);
            }
            boolean ok = response.optBoolean("ok", false);
            if (("host".equals(operation) || "join".equals(operation)) && !ok) {
                restoreOperationNetwork(bindingChange);
            }
            if (ok && "host".equals(operation)) {
                roomActive = true;
                CaptureService.setRoomActive(true);
                mainHandler.post(this::startHostService);
                refreshKeepScreenOn();
            } else if (ok && "join".equals(operation)) {
                roomActive = true;
                CaptureService.setRoomActive(true);
                refreshKeepScreenOn();
            } else if ("leave".equals(operation)) {
                restoreRoomNetworkBinding();
                mainHandler.post(this::stopHostService);
                markRoomLeft();
            }
            if ("take".equals(operation)) {
                String state = request.optString("state", "");
                if (ok && "start".equals(state)) roomTakeRecording = true;
                else if (ok && ("stop".equals(state) || "finish".equals(state))) roomTakeRecording = false;
                refreshKeepScreenOn();
            }
            return response.toString();
        } catch (JSONException error) {
            restoreOperationNetwork(bindingChange);
            if ("leave".equals(operation)) {
                restoreRoomNetworkBinding();
                mainHandler.post(this::stopHostService);
                markRoomLeft();
            }
            return result == null ? errorJson("Rust returned no response.", localInterface) : result;
        }
    }

    private String errorJson(String error, JSONObject localInterface) {
        try {
            JSONObject response = new JSONObject().put("ok", false).put("error", error);
            if (localInterface != null) {
                response.put("localInterface", localInterface);
            }
            return response.toString();
        } catch (JSONException impossible) {
            return "{\"ok\":false,\"error\":\"Native room control unavailable\"}";
        }
    }

    private void setRoomTorDirectory(JSONObject request) throws JSONException {
        File directory = new File(getNoBackupFilesDir(), "castcorder-tor");
        if (!directory.isDirectory() && !directory.mkdir()) return;
        try {
            Os.chmod(directory.getAbsolutePath(), 0700);
        } catch (ErrnoException error) {
            return;
        }
        request.put("_torDirectory", directory.getAbsolutePath());
    }

    private void startHostService() {
        Intent intent = new Intent(this, RoomHostService.class).setAction(RoomHostService.ACTION_START);
        if (Build.VERSION.SDK_INT >= 26) {
            startForegroundService(intent);
        } else {
            startService(intent);
        }
    }

    private void stopHostService() {
        stopService(new Intent(this, RoomHostService.class));
    }

    private void startCaptureService() {
        if (CaptureService.hasSoloCapture()) {
            replyCaptureService(false);
            return;
        }
        ResultReceiver receiver = new ResultReceiver(mainHandler) {
            @Override
            protected void onReceiveResult(int resultCode, Bundle resultData) {
                if (resultCode == CaptureService.STOP_REQUESTED) {
                    if (hasTrustedPage()) webView.evaluateJavascript("window.castcorderStopCapture?.()", null);
                    else stopCaptureService();
                    return;
                }
                captureServiceRunning = resultCode == CaptureService.READY;
                refreshPictureInPictureParams();
                refreshKeepScreenOn();
                replyCaptureService(captureServiceRunning);
            }
        };
        try {
            startForegroundService(new Intent(this, CaptureService.class).putExtra(CaptureService.REPLY, receiver));
        } catch (RuntimeException failure) {
            replyCaptureService(false);
        }
    }

    private void stopCaptureService() {
        captureServiceRunning = false;
        refreshPictureInPictureParams();
        refreshKeepScreenOn();
        if (!CaptureService.hasSoloCapture()) stopService(new Intent(this, CaptureService.class));
    }

    private void replyCaptureService(boolean ready) {
        if (hasTrustedPage()) {
            webView.evaluateJavascript("window.castcorderCaptureServiceReply?.(" + ready + ")", null);
        }
    }

    private boolean hasTrustedPage() {
        String url = webView == null ? null : webView.getUrl();
        return url != null && isTrustedAssetUri(Uri.parse(url));
    }

    void onNativeSoloState(String phase, String name, long bytes, String error) {
        onNativeSoloState(phase, name, bytes, error, CaptureService.soloKind());
    }

    void onNativeSoloState(String phase, String name, long bytes, String error, String kind) {
        nativeSoloRecording = "starting".equals(phase) || "recording".equals(phase) || "stopping".equals(phase);
        refreshKeepScreenOn();
        if (hasTrustedPage()) {
            webView.evaluateJavascript("window.castcorderNativeSoloChanged?.("
                + JSONObject.quote(phase) + "," + JSONObject.quote(name == null ? "" : name) + ","
                + bytes + "," + JSONObject.quote(error == null ? "" : error) + ","
                + JSONObject.quote(kind == null ? "" : kind) + ")", null);
        }
    }

    void onNativePreview(String jpeg, int rotation, boolean frontFacing) {
        if (hasTrustedPage()) {
            webView.evaluateJavascript("window.castcorderNativePreview?.("
                + JSONObject.quote(jpeg) + "," + rotation + "," + frontFacing + ")", null);
        }
    }

    private String localDownloads() {
        ArrayList<JSONObject> files = new ArrayList<>();
        Set<String> soloIds = getSharedPreferences(CaptureService.SOLO_PREFERENCES, MODE_PRIVATE)
            .getStringSet(CaptureService.SOLO_DOWNLOAD_IDS, Collections.emptySet());
        Set<String> soloAudioIds = getSharedPreferences(CaptureService.SOLO_PREFERENCES, MODE_PRIVATE)
            .getStringSet(CaptureService.SOLO_AUDIO_DOWNLOAD_IDS, Collections.emptySet());
        appendLocalVideoRows(files, MediaStore.Video.Media.EXTERNAL_CONTENT_URI,
            "Movies/Castcorder/", "videos", soloIds);
        appendLocalVideoRows(files, MediaStore.Downloads.EXTERNAL_CONTENT_URI,
            "Download/Castcorder/", "downloads", soloIds);
        appendLocalAudioRows(files, MediaStore.Audio.Media.EXTERNAL_CONTENT_URI,
            "Music/Castcorder/", soloAudioIds);
        files.sort((left, right) -> Long.compare(right.optLong("createdAtMs"), left.optLong("createdAtMs")));
        JSONArray results = new JSONArray();
        for (JSONObject file : files) results.put(file);
        return results.toString();
    }

    private void appendLocalVideoRows(
        List<JSONObject> files,
        Uri collectionUri,
        String relativePath,
        String collection,
        Set<String> soloIds
    ) {
        String[] fields = {MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME,
            MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.DATE_ADDED};
        try (Cursor cursor = getContentResolver().query(collectionUri, fields,
                "relative_path = ? AND owner_package_name = ? AND is_pending = 0",
                new String[]{relativePath, getPackageName()}, "date_added DESC")) {
            while (cursor != null && cursor.moveToNext()) {
                long id = cursor.getLong(0);
                files.add(new JSONObject().put("id", id).put("collection", collection).put("name", cursor.getString(1))
                    .put("size", cursor.getLong(2)).put("createdAtMs", cursor.getLong(3) * 1000L)
                    .put("nativeSolo", soloIds.contains(Long.toString(id))));
            }
        } catch (JSONException | RuntimeException unavailable) {
            // A MediaStore provider can be temporarily unavailable; still return rows from the other collection.
        }
    }

    private void appendLocalAudioRows(List<JSONObject> files, Uri collectionUri, String relativePath,
            Set<String> soloAudioIds) {
        String[] fields = {MediaStore.MediaColumns._ID, MediaStore.MediaColumns.DISPLAY_NAME,
            MediaStore.MediaColumns.SIZE, MediaStore.MediaColumns.DATE_ADDED, MediaStore.MediaColumns.MIME_TYPE};
        try (Cursor cursor = getContentResolver().query(collectionUri, fields,
                "relative_path = ? AND owner_package_name = ? AND is_pending = 0",
                new String[]{relativePath, getPackageName()}, "date_added DESC")) {
            while (cursor != null && cursor.moveToNext()) {
                long id = cursor.getLong(0);
                String mime = cursor.getString(4);
                files.add(new JSONObject().put("id", id).put("collection", "audios")
                    .put("name", cursor.getString(1)).put("size", cursor.getLong(2))
                    .put("createdAtMs", cursor.getLong(3) * 1000L)
                    .put("nativeSolo", soloAudioIds.contains(Long.toString(id)))
                    .put("mime", mime == null ? "audio/mp4" : mime));
            }
        } catch (JSONException | RuntimeException unavailable) {
            // A provider can be temporarily unavailable; preserve rows from other collections.
        }
    }

    private boolean isOwnedCastcorderVideo(long id, String collection) {
        Uri uri = localVideoUri(id, collection);
        if (uri == null) return false;
        String expectedPath = "videos".equals(collection) ? "Movies/Castcorder/" : "Download/Castcorder/";
        String[] fields = {MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.OWNER_PACKAGE_NAME,
            MediaStore.MediaColumns.IS_PENDING};
        try (Cursor cursor = getContentResolver().query(uri, fields, null, null, null)) {
            return cursor != null && cursor.moveToFirst()
                && expectedPath.equals(cursor.getString(0))
                && getPackageName().equals(cursor.getString(1))
                && !cursor.isNull(2)
                && cursor.getInt(2) == 0;
        } catch (RuntimeException unavailable) {
            return false;
        }
    }

    private boolean isOwnedCastcorderAudio(long id, String collection) {
        Uri uri = localAudioUri(id, collection);
        if (uri == null) return false;
        String[] fields = {MediaStore.MediaColumns.RELATIVE_PATH, MediaStore.MediaColumns.OWNER_PACKAGE_NAME,
            MediaStore.MediaColumns.IS_PENDING, MediaStore.MediaColumns.MIME_TYPE};
        try (Cursor cursor = getContentResolver().query(uri, fields, null, null, null)) {
            return cursor != null && cursor.moveToFirst()
                && "Music/Castcorder/".equals(cursor.getString(0))
                && getPackageName().equals(cursor.getString(1))
                && !cursor.isNull(2) && cursor.getInt(2) == 0
                && "audio/mp4".equals(cursor.getString(3));
        } catch (RuntimeException unavailable) {
            return false;
        }
    }

    private static Uri localVideoUri(long id, String collection) {
        if (id <= 0) return null;
        if ("videos".equals(collection)) {
            return ContentUris.withAppendedId(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, id);
        }
        if ("downloads".equals(collection)) {
            return ContentUris.withAppendedId(MediaStore.Downloads.EXTERNAL_CONTENT_URI, id);
        }
        return null;
    }

    private static Uri localAudioUri(long id, String collection) {
        if (id <= 0 || !"audios".equals(collection)) return null;
        return ContentUris.withAppendedId(MediaStore.Audio.Media.EXTERNAL_CONTENT_URI, id);
    }

    private String localAudioDisplayName(long id, String collection) {
        Uri uri = localAudioUri(id, collection);
        if (uri == null) return "Castcorder audio recording";
        try (Cursor cursor = getContentResolver().query(uri,
                new String[] {MediaStore.MediaColumns.DISPLAY_NAME}, null, null, null)) {
            return cursor != null && cursor.moveToFirst() && cursor.getString(0) != null
                ? cursor.getString(0) : "Castcorder audio recording";
        } catch (RuntimeException unavailable) {
            return "Castcorder audio recording";
        }
    }

    private String deleteOwnedCastcorderVideo(long id, String collection) {
        Uri uri = localVideoUri(id, collection);
        if (uri == null || !isOwnedCastcorderVideo(id, collection)) {
            return "ERROR:Recording was not found in Castcorder's video collection.";
        }
        try {
            // The row was just verified against its exact app-owned Castcorder path above.
            // Some MediaStore providers return zero for item-URI deletes with an extra selection.
            int deleted = getContentResolver().delete(uri, null, null);
            return deleted > 0 ? "OK" : "ERROR:Recording could not be deleted.";
        } catch (RuntimeException unavailable) {
            return "ERROR:Android could not delete this Castcorder recording.";
        }
    }

    private String deleteOwnedCastcorderAudio(long id, String collection) {
        Uri uri = localAudioUri(id, collection);
        if (uri == null || !isOwnedCastcorderAudio(id, collection)) {
            return "ERROR:Recording was not found in Castcorder's audio collection.";
        }
        try {
            int deleted = getContentResolver().delete(uri, null, null);
            return deleted > 0 ? "OK" : "ERROR:Recording could not be deleted.";
        } catch (RuntimeException unavailable) {
            return "ERROR:Android could not delete this Castcorder recording.";
        }
    }

    private String recordingFormats() {
        try {
            return NativeSoloRecorder.getCapabilities(this).toString();
        } catch (RuntimeException | LinkageError unavailable) {
            return "{}";
        }
    }

    private boolean hasPermission(String permission) {
        return checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    private static boolean isAppPermissionOrigin(Uri origin) {
        if (origin == null || !"https".equalsIgnoreCase(origin.getScheme())
            || !APP_ASSET_HOST.equalsIgnoreCase(origin.getHost())
            || (origin.getPort() != -1 && origin.getPort() != 443)
            || origin.getUserInfo() != null || origin.getQuery() != null || origin.getFragment() != null) {
            return false;
        }
        String path = origin.getPath();
        return path == null || path.isEmpty() || "/".equals(path);
    }

    private void ensureCaptureAccess() {
        pendingCaptureCheck = true;
        ArrayList<String> missing = new ArrayList<>();
        if (!hasPermission(Manifest.permission.CAMERA)) missing.add(Manifest.permission.CAMERA);
        if (!hasPermission(Manifest.permission.RECORD_AUDIO)) missing.add(Manifest.permission.RECORD_AUDIO);
        requestCaptureAccess(missing);
    }

    private void requestCaptureAccess(ArrayList<String> missing) {
        if (capturePermissionPromptOpen) return;
        if (missing.isEmpty()) {
            onCapturePermissionResult();
            return;
        }
        capturePermissionPromptOpen = true;
        requestPermissions(missing.toArray(new String[0]), REQUEST_CAPTURE_PERMISSIONS);
    }

    private void onWebPermissionRequest(PermissionRequest request) {
        if (request == null || !isAppPermissionOrigin(request.getOrigin())) {
            if (request != null) {
                request.deny();
            }
            return;
        }

        ArrayList<String> missing = new ArrayList<>();
        String[] resources = request.getResources();
        if (resources == null || resources.length == 0) {
            request.deny();
            return;
        }
        for (String resource : resources) {
            if (PermissionRequest.RESOURCE_VIDEO_CAPTURE.equals(resource)) {
                if (!hasPermission(Manifest.permission.CAMERA)) {
                    missing.add(Manifest.permission.CAMERA);
                }
            } else if (PermissionRequest.RESOURCE_AUDIO_CAPTURE.equals(resource)) {
                if (!hasPermission(Manifest.permission.RECORD_AUDIO)) {
                    missing.add(Manifest.permission.RECORD_AUDIO);
                }
            } else {
                request.deny();
                return;
            }
        }

        if (missing.isEmpty()) {
            request.grant(request.getResources());
            return;
        }

        pendingCapturePermissions.add(new PendingCapturePermission(request, request.getResources()));
        requestCaptureAccess(missing);
    }

    private void onCapturePermissionResult() {
        capturePermissionPromptOpen = false;
        if (pendingCaptureCheck) {
            pendingCaptureCheck = false;
            if (webView != null) {
                boolean allowed = hasPermission(Manifest.permission.CAMERA)
                    && hasPermission(Manifest.permission.RECORD_AUDIO);
                webView.evaluateJavascript("window.castcorderCaptureReply?.(" + allowed + ")", null);
            }
        }
        ArrayList<PendingCapturePermission> pending = new ArrayList<>(pendingCapturePermissions);
        pendingCapturePermissions.clear();
        for (PendingCapturePermission item : pending) {
            if (!isAppPermissionOrigin(item.request.getOrigin())) {
                item.request.deny();
                continue;
            }
            ArrayList<String> granted = new ArrayList<>();
            for (String resource : item.resources) {
                if (PermissionRequest.RESOURCE_VIDEO_CAPTURE.equals(resource) && hasPermission(Manifest.permission.CAMERA)) {
                    granted.add(resource);
                } else if (PermissionRequest.RESOURCE_AUDIO_CAPTURE.equals(resource) && hasPermission(Manifest.permission.RECORD_AUDIO)) {
                    granted.add(resource);
                }
            }
            if (granted.isEmpty()) {
                item.request.deny();
            } else {
                item.request.grant(granted.toArray(new String[0]));
            }
        }
        if (pendingNativeAudioPermission) {
            String name = pendingNativeAudioName;
            String settings = pendingNativeAudioSettings;
            pendingNativeAudioPermission = false;
            pendingNativeAudioName = null;
            pendingNativeAudioSettings = null;
            if (hasPermission(Manifest.permission.RECORD_AUDIO)) {
                startNativeCapture(name, settings, "audio");
            } else {
                onNativeSoloState("failed", "", 0,
                    "Allow microphone access before recording audio.", "audio");
            }
        }
    }

    @Override
    public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (updateBridge != null && updateBridge.onRequestPermissionsResult(requestCode, permissions, grantResults)) return;
        if (requestCode == REQUEST_CAPTURE_PERMISSIONS) {
            onCapturePermissionResult();
        }
    }

    private static boolean isTrustedAssetUri(Uri uri) {
        return uri != null
            && "https".equalsIgnoreCase(uri.getScheme())
            && "appassets.androidplatform.net".equalsIgnoreCase(uri.getHost())
            && uri.getPort() == -1
            && uri.getUserInfo() == null
            && uri.getPath() != null
            && uri.getPath().startsWith("/assets/")
            && !uri.getPath().contains("\\")
            && !hasParentSegment(uri.getPath());
    }

    private static boolean hasParentSegment(String path) {
        for (String part : path.split("/")) {
            if ("..".equals(part) || ".".equals(part)) {
                return true;
            }
        }
        return false;
    }

    private final class BundledOnlyWebViewClient extends WebViewClient {
        @Override
        public void onPageStarted(WebView view, String url, android.graphics.Bitmap favicon) {
            trustedPageCommitted = false;
        }

        @Override
        public void onPageCommitVisible(WebView view, String url) {
            trustedPageCommitted = view == webView && url != null && isTrustedAssetUri(Uri.parse(url));
        }

        @Override
        public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
            return !isTrustedAssetUri(request.getUrl());
        }

        @Override
        public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
            Uri uri = request.getUrl();
            if (!isTrustedAssetUri(uri)) {
                return blockedResponse();
            }
            String path = uri.getPath().substring("/assets/".length());
            if (path.isEmpty()) {
                return notFoundResponse();
            }
            try {
                InputStream stream = getAssets().open(path);
                return new WebResourceResponse(mimeType(path), "utf-8", 200, "OK", secureHeaders(), stream);
            } catch (IOException | RuntimeException ignored) {
                return notFoundResponse();
            }
        }

        @Override
        public void onReceivedSslError(WebView view, SslErrorHandler handler, SslError error) {
            handler.cancel();
        }
    }

    private final class CapturePermissionChromeClient extends WebChromeClient {
        @Override
        public void onPermissionRequest(PermissionRequest request) {
            runOnUiThread(() -> onWebPermissionRequest(request));
        }

        @Override
        public void onPermissionRequestCanceled(PermissionRequest request) {
            runOnUiThread(() -> pendingCapturePermissions.removeIf(item -> item.request == request));
        }

        @Override
        public boolean onConsoleMessage(ConsoleMessage message) {
            // Avoid logging room invites, video metadata or user-supplied content.
            return true;
        }
    }

    private static Map<String, String> secureHeaders() {
        HashMap<String, String> headers = new HashMap<>();
        headers.put("Access-Control-Allow-Origin", APP_ORIGIN);
        headers.put("Content-Security-Policy", "default-src 'self'; base-uri 'none'; object-src 'none'; frame-src 'none'; form-action 'none'; script-src 'self' 'wasm-unsafe-eval'; style-src 'self' 'unsafe-inline'; img-src 'self' data: blob:; media-src 'self' blob:; connect-src 'self' blob:; worker-src 'self' blob:; frame-ancestors 'none'");
        headers.put("X-Content-Type-Options", "nosniff");
        headers.put("Referrer-Policy", "no-referrer");
        headers.put("Cross-Origin-Opener-Policy", "same-origin");
        headers.put("Cross-Origin-Embedder-Policy", "credentialless");
        headers.put("Cache-Control", "no-store");
        return headers;
    }

    private static WebResourceResponse blockedResponse() {
        return new WebResourceResponse("text/plain", "utf-8", 403, "Blocked", secureHeaders(), new ByteArrayInputStream(new byte[0]));
    }

    private static WebResourceResponse notFoundResponse() {
        return new WebResourceResponse("text/plain", "utf-8", 404, "Not Found", secureHeaders(), new ByteArrayInputStream(new byte[0]));
    }

    private static String mimeType(String path) {
        String lower = path.toLowerCase(Locale.ROOT);
        if (lower.endsWith(".html")) return MIME_HTML;
        if (lower.endsWith(".js") || lower.endsWith(".mjs")) return "text/javascript";
        if (lower.endsWith(".css")) return "text/css";
        if (lower.endsWith(".wasm")) return "application/wasm";
        if (lower.endsWith(".json") || lower.endsWith(".webmanifest")) return "application/json";
        if (lower.endsWith(".svg")) return "image/svg+xml";
        if (lower.endsWith(".png")) return "image/png";
        if (lower.endsWith(".jpg") || lower.endsWith(".jpeg")) return "image/jpeg";
        if (lower.endsWith(".webp")) return "image/webp";
        if (lower.endsWith(".ico")) return "image/x-icon";
        if (lower.endsWith(".woff2")) return "font/woff2";
        if (lower.endsWith(".woff")) return "font/woff";
        if (lower.endsWith(".ttf")) return "font/ttf";
        if (lower.endsWith(".webm")) return "video/webm";
        if (lower.endsWith(".mp4")) return "video/mp4";
        return "application/octet-stream";
    }

    private void startNativeCapture(String name, String settingsJson, String kind) {
        if (!hasTrustedPage()) return;
        if (CaptureService.hasSoloCapture() || roomActive || roomTakeRecording || CaptureService.isRoomActive()) {
            onNativeSoloState("failed", "", 0,
                "Stop the active room or recording before starting another capture.", kind);
            return;
        }
        boolean audioOnly = "audio".equals(kind);
        if (audioOnly && !hasPermission(Manifest.permission.RECORD_AUDIO)) {
            pendingNativeAudioPermission = true;
            pendingNativeAudioName = name;
            pendingNativeAudioSettings = settingsJson;
            ArrayList<String> missing = new ArrayList<>();
            missing.add(Manifest.permission.RECORD_AUDIO);
            requestCaptureAccess(missing);
            return;
        }
        if (!hasPermission(Manifest.permission.RECORD_AUDIO)
            || (!audioOnly && !hasPermission(Manifest.permission.CAMERA))) {
            onNativeSoloState("failed", "", 0,
                audioOnly ? "Allow microphone access before recording audio."
                    : "Allow camera and microphone before recording video.", kind);
            return;
        }
        try {
            if (settingsJson != null && settingsJson.length() > 16 * 1024) {
                throw new JSONException("Native recording settings are too large.");
            }
            JSONObject settings = settingsJson == null ? new JSONObject() : new JSONObject(settingsJson);
            Intent intent = new Intent(MainActivity.this, CaptureService.class)
                .setAction(audioOnly ? CaptureService.ACTION_RECORD_AUDIO : CaptureService.ACTION_RECORD_SOLO)
                .putExtra(CaptureService.SOLO_NAME, name)
                .putExtra(CaptureService.SOLO_MICROPHONE_ID, settings.optInt("microphoneId", -1));
            if (audioOnly) {
                intent.putExtra(CaptureService.SOLO_AUDIO_BITRATE_BPS,
                    settings.optInt("audioBitrateBps", NativeAudioRecorder.DEFAULT_AUDIO_BITRATE_BPS));
            } else {
                if (settings.has("codec")) {
                    intent.putExtra(CaptureService.SOLO_VIDEO_CODEC, settings.optString("codec", ""));
                }
                if (settings.has("bitrateBps")) {
                    intent.putExtra(CaptureService.SOLO_VIDEO_BITRATE_BPS, settings.optInt("bitrateBps", 0));
                }
                if (settings.has("fps")) {
                    intent.putExtra(CaptureService.SOLO_FPS,
                        settings.optInt("fps", NativeSoloRecorder.DEFAULT_FRAME_RATE_FPS));
                }
                if (settings.has("cameraId")) {
                    intent.putExtra(CaptureService.SOLO_CAMERA_ID, settings.optString("cameraId", ""));
                }
                if (settings.has("zoom")) {
                    intent.putExtra(CaptureService.SOLO_ZOOM, (float) settings.optDouble("zoom", 1.0));
                }
                if (settings.has("exposure")) {
                    intent.putExtra(CaptureService.SOLO_EXPOSURE, settings.optInt("exposure", 0));
                }
            }
            if (captureServiceRunning || CaptureService.isRoomCaptureActive()) stopCaptureService();
            startForegroundService(intent);
        } catch (JSONException | RuntimeException error) {
            onNativeSoloState("failed", "", 0,
                audioOnly ? "Android could not start microphone recording."
                    : "Android could not start camera and microphone recording.", kind);
        }
    }

    private final class RoomNativeBridge {
        @android.webkit.JavascriptInterface
        public void ensureCapturePermissions() {
            mainHandler.post(() -> {
                if (hasTrustedPage()) ensureCaptureAccess();
            });
        }

        @android.webkit.JavascriptInterface
        public void setBackgroundCapture(boolean active) {
            mainHandler.post(() -> {
                if (!hasTrustedPage()) return;
                if (active) startCaptureService();
                else stopCaptureService();
            });
        }

        @android.webkit.JavascriptInterface
        public void startNativeSolo(String name, String settingsJson) {
            mainHandler.post(() -> startNativeCapture(name, settingsJson, "video"));
        }

        @android.webkit.JavascriptInterface
        public void startNativeAudio(String name, String settingsJson) {
            mainHandler.post(() -> startNativeCapture(name, settingsJson, "audio"));
        }

        @android.webkit.JavascriptInterface
        public void stopNativeSolo() {
            mainHandler.post(() -> {
                if (hasTrustedPage() && CaptureService.hasSoloCapture()) {
                    startService(new Intent(MainActivity.this, CaptureService.class).setAction(CaptureService.ACTION_STOP));
                }
            });
        }

        @android.webkit.JavascriptInterface
        public void adjustNativeControls(float zoomRatio, int exposureIndex) {
            mainHandler.post(() -> {
                if (!hasTrustedPage()) return;
                CaptureService.adjustSoloControls(zoomRatio, exposureIndex);
            });
        }

        @android.webkit.JavascriptInterface
        public String nativeSoloStatus() {
            return CaptureService.soloStatus();
        }

        @android.webkit.JavascriptInterface
        public String nativeSoloKind() {
            return trustedPageCommitted ? CaptureService.soloKind() : "";
        }

        @android.webkit.JavascriptInterface
        public int nativeSoloFrameRate() {
            return trustedPageCommitted ? CaptureService.soloFrameRateFps() : 0;
        }

        @android.webkit.JavascriptInterface
        public String getRecordingFormats() {
            return recordingFormats();
        }

        @android.webkit.JavascriptInterface
        public String localDownloads() {
            return MainActivity.this.localDownloads();
        }

        @android.webkit.JavascriptInterface
        public void setControlLabelsVisible(boolean visible) {
            controlLabelsVisible = visible;
        }

        @android.webkit.JavascriptInterface
        public void playLocalVideo(long id, String collection) {
            mainHandler.post(() -> {
                if (!hasTrustedPage()) return;
                Uri uri = localVideoUri(id, collection);
                if (uri == null || !isOwnedCastcorderVideo(id, collection)) {
                    webView.evaluateJavascript("window.castcorderPlaybackUnavailable?.()", null);
                    return;
                }
                try {
                    recordingPlayer.open(uri, controlLabelsVisible);
                } catch (RuntimeException unavailable) {
                    webView.evaluateJavascript("window.castcorderPlaybackUnavailable?.()", null);
                }
            });
        }

        @android.webkit.JavascriptInterface
        public void playLocalAudio(long id, String collection) {
            mainHandler.post(() -> {
                if (!hasTrustedPage()) return;
                Uri uri = localAudioUri(id, collection);
                if (uri == null || !isOwnedCastcorderAudio(id, collection)) {
                    webView.evaluateJavascript("window.castcorderPlaybackUnavailable?.()", null);
                    return;
                }
                try {
                    recordingPlayer.openAudio(uri, localAudioDisplayName(id, collection), controlLabelsVisible);
                } catch (RuntimeException unavailable) {
                    webView.evaluateJavascript("window.castcorderPlaybackUnavailable?.()", null);
                }
            });
        }

        @android.webkit.JavascriptInterface
        public String deleteLocalVideo(long id, String collection) {
            // JavaScript bridge callbacks cannot call methods on the UI-thread WebView.
            if (!trustedPageCommitted) return "ERROR:Castcorder is not showing the local recordings page.";
            return deleteOwnedCastcorderVideo(id, collection);
        }

        @android.webkit.JavascriptInterface
        public String deleteLocalAudio(long id, String collection) {
            if (!trustedPageCommitted) return "ERROR:Castcorder is not showing the local recordings page.";
            return deleteOwnedCastcorderAudio(id, collection);
        }

        @android.webkit.JavascriptInterface
        public void playDownload(long id) {
            mainHandler.post(() -> {
                if (!hasTrustedPage() || id <= 0) return;
                try {
                    if (!isOwnedCastcorderVideo(id, "downloads")) {
                        webView.evaluateJavascript("window.castcorderPlaybackUnavailable?.()", null);
                        return;
                    }
                    recordingPlayer.open(localVideoUri(id, "downloads"), controlLabelsVisible);
                } catch (RuntimeException unavailable) {
                    webView.evaluateJavascript("window.castcorderPlaybackUnavailable?.()", null);
                }
            });
        }

        @android.webkit.JavascriptInterface
        public String playbackStatus() {
            return recordingPlayer.status();
        }

        @android.webkit.JavascriptInterface
        public void enterVideoPictureInPicture() {
            mainHandler.post(() -> {
                if (!hasTrustedPage()) return;
                if (!tryPictureInPicture()) {
                    webView.evaluateJavascript("window.castcorderPictureInPictureUnavailable?.()", null);
                }
            });
        }

        @android.webkit.JavascriptInterface
        public String call(String json) {
            if (json == null || json.length() > 64 * 1024) {
                return errorJson("Room request is empty or too large.", null);
            }
            return dispatchRoomControl(json);
        }

        @android.webkit.JavascriptInterface
        public boolean callAsync(String id, String json) {
            if (id == null || !id.matches("[0-9]{1,12}") || json == null || json.length() > 64 * 1024) {
                return false;
            }
            try {
                roomControlExecutor.execute(() -> {
                    String result = dispatchRoomControl(json);
                    mainHandler.post(() -> {
                        if (webView != null) {
                            String reply = "window.castcorderRoomReply?.(" + JSONObject.quote(id)
                                + "," + JSONObject.quote(result) + ")";
                            webView.evaluateJavascript(reply, null);
                        }
                    });
                });
                return true;
            } catch (RejectedExecutionException error) {
                return false;
            }
        }

        @android.webkit.JavascriptInterface
        public String beginExport(String name, String mime) {
            return beginExportFile(name, mime);
        }

        @android.webkit.JavascriptInterface
        public String writeExport(String id, String base64) {
            return writeExportChunk(id, base64);
        }

        @android.webkit.JavascriptInterface
        public String finishExport(String id) {
            return finishExportFile(id);
        }

        @android.webkit.JavascriptInterface
        public String abortExport(String id) {
            return abortExportFile(id);
        }
    }

    private String beginExportFile(String name, String mimeType) {
        if (Build.VERSION.SDK_INT < 29) {
            return exportError("Android 10 or later is required for safe Photos export.");
        }
        if (!isSafeExportName(name)) {
            return exportError("Choose a simple file name without path separators or parent-directory segments.");
        }
        String mime = allowedExportMime(mimeType);
        if (mime == null) {
            return exportError("Only MP4 and WebM video files can be exported.");
        }

        Uri uri = null;
        OutputStream stream = null;
        try {
            android.content.ContentValues values = new android.content.ContentValues();
            values.put(android.provider.MediaStore.MediaColumns.DISPLAY_NAME, name);
            values.put(android.provider.MediaStore.MediaColumns.MIME_TYPE, mime);
            values.put(android.provider.MediaStore.MediaColumns.RELATIVE_PATH, "Movies/Castcorder/");
            values.put(android.provider.MediaStore.MediaColumns.IS_PENDING, 1);
            uri = getContentResolver().insert(MediaStore.Video.Media.EXTERNAL_CONTENT_URI, values);
            if (uri == null) {
                return exportError("Android could not create the Castcorder Photos album item.");
            }
            stream = getContentResolver().openOutputStream(uri, "w");
            if (stream == null) {
                getContentResolver().delete(uri, null, null);
                return exportError("Android could not open the Photos item for writing.");
            }
            String id = UUID.randomUUID().toString();
            exports.put(id, new PendingExport(uri, stream));
            return id;
        } catch (IOException | RuntimeException error) {
            closeQuietly(stream);
            if (uri != null) {
                getContentResolver().delete(uri, null, null);
            }
            return exportError("Could not create Photos export: " + error.getMessage());
        }
    }

    private String writeExportChunk(String id, String base64) {
        if (id == null || base64 == null || base64.length() > ((MAX_EXPORT_CHUNK_BYTES + 2) / 3) * 4 + 16) {
            return exportError("Export chunk is too large or invalid.");
        }
        PendingExport export = exports.get(id);
        if (export == null) {
            return exportError("The export session is no longer open.");
        }
        try {
            byte[] bytes = Base64.decode(base64, Base64.DEFAULT);
            if (bytes.length > MAX_EXPORT_CHUNK_BYTES) {
                return exportError("Export chunk exceeds the 4 MiB limit.");
            }
            synchronized (export) {
                export.stream.write(bytes);
            }
            return "OK";
        } catch (IOException | RuntimeException error) {
            return exportError("Could not write export chunk: " + error.getMessage());
        }
    }

    private String finishExportFile(String id) {
        PendingExport export = exports.remove(id);
        if (export == null) {
            return exportError("The export session is no longer open.");
        }
        try {
            synchronized (export) {
                export.stream.flush();
                export.stream.close();
            }
            android.content.ContentValues values = new android.content.ContentValues();
            values.put(android.provider.MediaStore.MediaColumns.IS_PENDING, 0);
            if (getContentResolver().update(export.uri, values, null, null) != 1) {
                getContentResolver().delete(export.uri, null, null);
                return exportError("Android could not publish the Castcorder Photos item.");
            }
            return "OK";
        } catch (IOException | RuntimeException error) {
            getContentResolver().delete(export.uri, null, null);
            return exportError("Could not finish Photos export: " + error.getMessage());
        }
    }

    private String abortExportFile(String id) {
        PendingExport export = exports.remove(id);
        if (export == null) {
            return "OK";
        }
        synchronized (export) {
            closeQuietly(export.stream);
        }
        getContentResolver().delete(export.uri, null, null);
        return "OK";
    }

    private static String allowedExportMime(String candidate) {
        if (candidate == null) {
            return null;
        }
        String mime = candidate.toLowerCase(Locale.ROOT).trim();
        if (mime.matches("video/webm(?:;\\s*codecs=(?:vp8|vp9)(?:,opus)?)?")) {
            return "video/webm";
        }
        if (mime.matches("video/mp4(?:;\\s*codecs=avc1\\.[0-9a-f]{6},mp4a\\.40\\.\\d+)?")) {
            return "video/mp4";
        }
        return null;
    }

    private static boolean isSafeExportName(String name) {
        if (name == null || name.isEmpty() || name.length() > 120 || ".".equals(name) || "..".equals(name)) {
            return false;
        }
        for (int i = 0; i < name.length(); i++) {
            char value = name.charAt(i);
            if (value == '/' || value == '\\' || Character.isISOControl(value)) {
                return false;
            }
        }
        return true;
    }

    private static String exportError(String message) {
        return "ERROR:" + (message == null ? "Unknown Photos export error" : message);
    }

    private static void closeQuietly(OutputStream stream) {
        if (stream != null) {
            try {
                stream.close();
            } catch (IOException ignored) {
                // Cleanup is best-effort; the pending MediaStore row is deleted separately.
            }
        }
    }

    private static final class PendingExport {
        final Uri uri;
        final OutputStream stream;

        PendingExport(Uri uri, OutputStream stream) {
            this.uri = uri;
            this.stream = stream;
        }
    }

    private static final class PendingCapturePermission {
        final PermissionRequest request;
        final String[] resources;

        PendingCapturePermission(PermissionRequest request, String[] resources) {
            this.request = request;
            this.resources = resources.clone();
        }
    }

    private static final class LanAddress {
        final String address;
        final int prefix;
        final String interfaceName;
        final Network network;
        final int score;

        LanAddress(String address, int prefix, String interfaceName, Network network, int score) {
            this.address = address;
            this.prefix = prefix;
            this.interfaceName = interfaceName;
            this.network = network;
            this.score = score;
        }
    }

    private static final class NetworkBindingChange {
        final Network previousBoundNetwork;
        final Network previousRoomNetwork;
        final boolean hadRoomBinding;
        final boolean changed;

        NetworkBindingChange(Network previousBoundNetwork, Network previousRoomNetwork, boolean hadRoomBinding, boolean changed) {
            this.previousBoundNetwork = previousBoundNetwork;
            this.previousRoomNetwork = previousRoomNetwork;
            this.hadRoomBinding = hadRoomBinding;
            this.changed = changed;
        }

        static NetworkBindingChange unchanged(Network currentRoomNetwork, boolean hasRoomBinding) {
            return new NetworkBindingChange(null, currentRoomNetwork, hasRoomBinding, false);
        }
    }

    private static final class LanAddressException extends Exception {
        LanAddressException(String message) {
            super(message);
        }
    }
}
