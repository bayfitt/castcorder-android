package com.bayfitt.castcorder;

import android.app.Activity;
import android.app.Dialog;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.Color;
import android.graphics.drawable.BitmapDrawable;
import android.graphics.drawable.Drawable;
import android.media.MediaPlayer;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.ViewGroup;
import android.view.Window;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.MediaController;
import android.widget.VideoView;
import java.io.IOException;
import java.io.InputStream;

/** Plays an app-owned Castcorder recording without handing it to another Android app. */
final class RecordingPlayer {
    private final Activity activity;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private Dialog dialog;
    private VideoView video;
    private boolean rendered;
    private boolean ended;
    private volatile String status = "{\"phase\":\"closed\"}";

    private final Runnable updatePosition = new Runnable() {
        @Override
        public void run() {
            if (video == null) return;
            boolean playing = video.isPlaying();
            video.setKeepScreenOn(playing);
            String phase = ended ? "ended" : playing ? "playing" : "paused";
            updateStatus(phase);
            if (!ended) handler.postDelayed(this, 250);
        }
    };

    RecordingPlayer(Activity activity) {
        this.activity = activity;
    }

    void open(Uri uri) {
        close();
        rendered = false;
        ended = false;
        final Dialog playerDialog = new Dialog(activity, android.R.style.Theme_Material_NoActionBar_Fullscreen);
        final VideoView player = new VideoView(activity);
        final FrameLayout content = new FrameLayout(activity);
        content.setBackgroundColor(Color.BLACK);
        content.addView(player, new FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER));
        Button back = new Button(activity);
        back.setAllCaps(false);
        back.setText("Back to recordings");
        back.setOnClickListener(view -> playerDialog.dismiss());
        FrameLayout.LayoutParams button = new FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP | Gravity.START);
        int margin = (int) (activity.getResources().getDisplayMetrics().density * 12);
        back.setCompoundDrawablePadding(margin / 2);
        back.setCompoundDrawablesRelative(backIcon(margin * 2), null, null, null);
        button.setMargins(margin, margin, margin, margin);
        content.addView(back, button);

        MediaController controller = new MediaController(activity);
        player.setMediaController(controller);
        player.setOnPreparedListener(media -> {
            if (video != player) return;
            player.start();
            player.setKeepScreenOn(true);
            handler.removeCallbacks(updatePosition);
            handler.post(updatePosition);
        });
        player.setOnInfoListener((media, what, extra) -> {
            if (video == player && what == MediaPlayer.MEDIA_INFO_VIDEO_RENDERING_START) rendered = true;
            return false;
        });
        player.setOnCompletionListener(media -> {
            if (video != player) return;
            ended = true;
            player.setKeepScreenOn(false);
            handler.removeCallbacks(updatePosition);
            updateStatus("ended");
        });
        player.setOnErrorListener((media, what, extra) -> {
            if (video != player) return false;
            ended = true;
            player.setKeepScreenOn(false);
            handler.removeCallbacks(updatePosition);
            status = "{\"phase\":\"error\"}";
            back.setText("Playback failed · Back");
            return true;
        });
        playerDialog.setOnDismissListener(dismissed -> {
            if (dialog != playerDialog) return;
            handler.removeCallbacks(updatePosition);
            video = null;
            dialog = null;
            status = "{\"phase\":\"closed\"}";
            player.setKeepScreenOn(false);
            player.stopPlayback();
        });
        dialog = playerDialog;
        video = player;
        status = "{\"phase\":\"opening\"}";
        playerDialog.setContentView(content);
        playerDialog.show();
        Window window = playerDialog.getWindow();
        if (window != null) window.setStatusBarColor(Color.BLACK);
        player.setVideoURI(uri);
    }

    String status() {
        return status;
    }

    void close() {
        if (dialog != null) dialog.dismiss();
    }

    private Drawable backIcon(int size) {
        Drawable icon = activity.getDrawable(android.R.drawable.ic_media_previous);
        try (InputStream source = activity.getAssets().open("fruit/back.png")) {
            Bitmap bitmap = BitmapFactory.decodeStream(source);
            if (bitmap != null) icon = new BitmapDrawable(activity.getResources(), bitmap);
        } catch (IOException missingArtwork) {
            // Use the bundled Android icon if the app artwork could not be opened.
        }
        if (icon != null) icon.setBounds(0, 0, size, size);
        return icon;
    }

    private void updateStatus(String phase) {
        status = "{\"phase\":\"" + phase + "\",\"positionMs\":" + video.getCurrentPosition()
            + ",\"durationMs\":" + video.getDuration() + ",\"rendered\":" + rendered + "}";
    }
}
