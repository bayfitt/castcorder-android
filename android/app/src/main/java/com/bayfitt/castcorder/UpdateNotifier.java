// SPDX-License-Identifier: 0BSD

package com.bayfitt.castcorder;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Build;

final class UpdateNotifier {
    static final String CHANNEL_ID = "castcorder_updates";
    private static final String KEY_LAST_NOTIFIED_VERSION = "last_notified_version_code";
    private static final int NOTIFICATION_ID = 7611;

    private UpdateNotifier() {}

    static boolean notificationsAvailable(Context context) {
        if (Build.VERSION.SDK_INT >= 33
                && context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS) != PackageManager.PERMISSION_GRANTED) {
            return false;
        }
        NotificationManager manager = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (manager == null || !manager.areNotificationsEnabled()) return false;
        ensureChannel(context, manager);
        if (Build.VERSION.SDK_INT >= 26) {
            NotificationChannel channel = manager.getNotificationChannel(CHANNEL_ID);
            return channel != null && channel.getImportance() != NotificationManager.IMPORTANCE_NONE;
        }
        return true;
    }

    static boolean notifyIfAvailable(Context context, UpdateCheckResult result) {
        if (result == null || !result.isAvailable() || !notificationsAvailable(context)) return false;
        SharedPreferences prefs = preferences(context);
        long lastNotified = prefs.getLong(KEY_LAST_NOTIFIED_VERSION, 0L);
        if (result.versionCode <= lastNotified) return false;

        NotificationManager manager = (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (manager == null) return false;
        Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(result.releaseUrl));
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        PendingIntent pending = PendingIntent.getActivity(context, (int) (result.versionCode & 0x7fffffff), intent,
            PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
        String title = "Castcorder update available";
        String text = "Version " + result.versionName + " (" + result.versionCode + ") is ready to download.";
        Notification notification = new Notification.Builder(context, CHANNEL_ID)
            .setSmallIcon(R.mipmap.ic_launcher)
            .setContentTitle(title)
            .setContentText(text)
            .setStyle(new Notification.BigTextStyle().bigText(text))
            .setContentIntent(pending)
            .setAutoCancel(true)
            .setCategory(Notification.CATEGORY_STATUS)
            .setPriority(Notification.PRIORITY_DEFAULT)
            .build();
        try {
            manager.notify(NOTIFICATION_ID, notification);
            prefs.edit().putLong(KEY_LAST_NOTIFIED_VERSION, result.versionCode).commit();
            return true;
        } catch (SecurityException denied) {
            return false;
        }
    }

    private static void ensureChannel(Context context, NotificationManager manager) {
        if (Build.VERSION.SDK_INT >= 26 && manager.getNotificationChannel(CHANNEL_ID) == null) {
            NotificationChannel channel = new NotificationChannel(CHANNEL_ID,
                "Castcorder updates", NotificationManager.IMPORTANCE_DEFAULT);
            channel.setDescription("Alerts when a newer Castcorder release is available");
            manager.createNotificationChannel(channel);
        }
    }

    private static SharedPreferences preferences(Context context) {
        return context.getSharedPreferences("castcorder_update_preferences", Context.MODE_PRIVATE);
    }
}
