// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import android.Manifest;
import android.app.Activity;
import android.content.ActivityNotFoundException;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;
import android.webkit.JavascriptInterface;
import android.webkit.WebView;

import org.json.JSONObject;

import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.function.BooleanSupplier;
import java.util.regex.Pattern;

/** Trusted local-WebView bridge for manual update checks, consent, and release-page handoff. */
public final class UpdateNativeBridge {
    public static final int REQUEST_NOTIFICATION_PERMISSION = 2412;

    private static final Pattern REQUEST_ID = Pattern.compile("[A-Za-z0-9_-]{1,64}");
    private static final ExecutorService CHECK_EXECUTOR = Executors.newSingleThreadExecutor(runnable -> {
        Thread thread = new Thread(runnable, "castcorder-manual-update-check");
        thread.setDaemon(true);
        return thread;
    });

    private final Activity activity;
    private final WebView webView;
    private final BooleanSupplier trustedPage;
    private final AtomicBoolean checkRunning = new AtomicBoolean(false);

    public UpdateNativeBridge(Activity activity, WebView webView, BooleanSupplier trustedPage) {
        this.activity = activity;
        this.webView = webView;
        this.trustedPage = trustedPage;
        UpdateScheduler.ensureDaily(activity.getApplicationContext());
    }

    @JavascriptInterface
    public void checkForUpdates(String requestId) {
        final String callbackId = requestId != null && REQUEST_ID.matcher(requestId).matches()
            ? requestId : "invalid_request";
        if (!isTrustedPage()) return;
        if (!checkRunning.compareAndSet(false, true)) {
            postResult(callbackId, UpdateCheckResult.error("check_in_progress"));
            return;
        }
        CHECK_EXECUTOR.execute(() -> {
            UpdateCheckResult result = new ReleaseUpdateChecker().check(activity.getApplicationContext());
            checkRunning.set(false);
            postResult(callbackId, result);
        });
    }

    /** Called only from an explicit user opt-in control; this never changes the daily job. */
    @JavascriptInterface
    public void requestNotificationPermission() {
        if (!isTrustedPage()) return;
        activity.runOnUiThread(() -> {
            if (activity.isFinishing() || activity.isDestroyed()) return;
            if (Build.VERSION.SDK_INT >= 33
                    && activity.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED) {
                activity.requestPermissions(new String[] { Manifest.permission.POST_NOTIFICATIONS },
                    REQUEST_NOTIFICATION_PERMISSION);
                return;
            }
            finishNotificationConsent(UpdateNotifier.notificationsAvailable(activity), "permission_granted");
        });
    }

    /** MainActivity forwards the matching Android runtime-permission result here. */
    public boolean onRequestPermissionsResult(int requestCode, String[] permissions, int[] grantResults) {
        if (requestCode != REQUEST_NOTIFICATION_PERMISSION) return false;
        boolean granted = grantResults != null && grantResults.length > 0
            && grantResults[0] == PackageManager.PERMISSION_GRANTED;
        boolean enabled = granted && UpdateNotifier.notificationsAvailable(activity);
        finishNotificationConsent(enabled, granted ? "notifications_disabled" : "permission_denied");
        return true;
    }

    @JavascriptInterface
    public void openRelease(String releaseUrl) {
        if (!isTrustedPage() || !isVerifiedReleaseUrl(releaseUrl)) {
            postCallback("onReleaseOpenResult", "false", JSONObject.quote("invalid_release_url"));
            return;
        }
        activity.runOnUiThread(() -> {
            try {
                Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(releaseUrl));
                activity.startActivity(intent);
                postCallback("onReleaseOpenResult", "true", JSONObject.quote("opened"));
            } catch (ActivityNotFoundException | SecurityException unavailable) {
                postCallback("onReleaseOpenResult", "false", JSONObject.quote("browser_unavailable"));
            }
        });
    }

    private void finishNotificationConsent(boolean enabled, String reason) {
        postCallback("onNotificationPermissionResult", Boolean.toString(enabled), JSONObject.quote(reason));
    }

    private void postResult(String requestId, UpdateCheckResult result) {
        final String idJson = JSONObject.quote(requestId);
        final String resultJson = result.toJson().toString();
        activity.runOnUiThread(() -> evaluate(
            "window.castcorderUpdates&&typeof window.castcorderUpdates.onCheckResult==='function'"
                + "&&window.castcorderUpdates.onCheckResult(" + idJson + "," + resultJson + ");"));
    }

    private void postCallback(String method, String firstArgument, String secondArgument) {
        activity.runOnUiThread(() -> evaluate(
            "window.castcorderUpdates&&typeof window.castcorderUpdates." + method + "==='function'"
                + "&&window.castcorderUpdates." + method + "(" + firstArgument + "," + secondArgument + ");"));
    }

    private void evaluate(String script) {
        if (!activity.isFinishing() && !activity.isDestroyed() && isTrustedPage() && webView != null) {
            webView.evaluateJavascript(script, null);
        }
    }

    private boolean isTrustedPage() {
        return trustedPage != null && trustedPage.getAsBoolean();
    }

    private boolean isVerifiedReleaseUrl(String url) {
        try {
            String repository = ReleaseUpdateClient.getConfiguredRepository(activity);
            return GithubReleaseParser.isVerifiedReleasePage(repository, url);
        } catch (ReleaseUpdateClient.UpdateFailure failure) {
            return false;
        }
    }
}
