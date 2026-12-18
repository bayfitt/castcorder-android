package com.bayfitt.castcorder;

import android.app.Activity;
import android.app.Dialog;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.drawable.BitmapDrawable;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.StateListDrawable;
import android.media.MediaPlayer;
import android.net.Uri;
import android.os.Handler;
import android.os.Looper;
import android.view.Gravity;
import android.view.ViewGroup;
import android.view.Window;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.MediaController;
import android.widget.SeekBar;
import android.widget.TextView;
import android.widget.VideoView;
import java.io.IOException;
import java.io.InputStream;

/** Plays an app-owned Castcorder recording without handing it to another Android app. */
final class RecordingPlayer {
    private final Activity activity;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private Dialog dialog;
    private VideoView video;
    private MediaPlayer audio;
    private SeekBar audioSeekBar;
    private TextView audioPosition;
    private TextView audioDuration;
    private Button audioPlayPause;
    private boolean rendered;
    private boolean ended;
    private volatile String status = "{\"phase\":\"closed\"}";

    private final Runnable updatePosition = new Runnable() {
        @Override
        public void run() {
            if (video != null) {
                boolean playing = video.isPlaying();
                video.setKeepScreenOn(playing);
                String phase = ended ? "ended" : playing ? "playing" : "paused";
                updateStatus(phase);
                if (!ended) handler.postDelayed(this, 250);
            } else if (audio != null) {
                boolean playing;
                try { playing = audio.isPlaying(); } catch (IllegalStateException unavailable) { playing = false; }
                int position = safeAudioPosition();
                int duration = safeAudioDuration();
                if (audioSeekBar != null && !audioSeekBar.isPressed()) audioSeekBar.setProgress(position);
                if (audioPosition != null) audioPosition.setText(formatTime(position));
                if (audioDuration != null) audioDuration.setText(formatTime(duration));
                if (audioPlayPause != null && audioPlayPause.length() > 0 && !ended) {
                    audioPlayPause.setText(playing ? "Pause" : "Play");
                }
                status = "{\"phase\":\"" + (ended ? "ended" : playing ? "playing" : "paused")
                    + "\",\"positionMs\":" + position + ",\"durationMs\":" + duration + ",\"rendered\":true}";
                if (!ended) handler.postDelayed(this, 250);
            }
        }
    };

    RecordingPlayer(Activity activity) {
        this.activity = activity;
    }

    void open(Uri uri, boolean labelsVisible) {
        close();
        rendered = false;
        ended = false;
        final Dialog playerDialog = new Dialog(activity, android.R.style.Theme_Material_NoActionBar_Fullscreen);
        final VideoView player = new VideoView(activity);
        final FrameLayout content = new FrameLayout(activity);
        content.setBackgroundColor(activity.getColor(R.color.castcorder_background));
        content.addView(player, new FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER));
        Button back = new Button(activity);
        back.setBackground(null);
        back.setAllCaps(false);
        back.setText(labelsVisible ? "Back to recordings" : "");
        back.setContentDescription("Back to recordings");
        back.setOnClickListener(view -> playerDialog.dismiss());
        FrameLayout.LayoutParams button = new FrameLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP | Gravity.START);
        int margin = (int) (activity.getResources().getDisplayMetrics().density * 12);
        back.setCompoundDrawablePadding(margin / 2);
        Drawable icon = backIcon(margin * 3);
        if (labelsVisible) back.setCompoundDrawablesRelative(icon, null, null, null);
        else back.setCompoundDrawablesRelative(null, icon, null, null);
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
            back.setContentDescription("Playback failed · Back");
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
        if (window != null) window.setStatusBarColor(activity.getColor(R.color.castcorder_background));
        player.setVideoURI(uri);
    }

    void openAudio(Uri uri, String displayName, boolean labelsVisible) {
        close();
        ended = false;
        rendered = false;
        final Dialog playerDialog = new Dialog(activity, android.R.style.Theme_Material_NoActionBar_Fullscreen);
        LinearLayout content = new LinearLayout(activity);
        content.setOrientation(LinearLayout.VERTICAL);
        content.setGravity(Gravity.CENTER);
        int inset = (int) (activity.getResources().getDisplayMetrics().density * 24);
        content.setPadding(inset, inset, inset, inset);
        content.setBackgroundColor(activity.getColor(R.color.castcorder_background));

        Button back = new Button(activity);
        back.setBackground(null);
        back.setAllCaps(false);
        back.setText(labelsVisible ? "Back to recordings" : "");
        back.setContentDescription("Back to recordings");
        back.setOnClickListener(view -> playerDialog.dismiss());
        LinearLayout.LayoutParams backLayout = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        backLayout.gravity = Gravity.START;
        content.addView(back, backLayout);

        TextView title = new TextView(activity);
        title.setText(displayName == null || displayName.trim().isEmpty()
            ? "Castcorder audio recording" : displayName);
        title.setTextColor(activity.getColor(android.R.color.white));
        title.setTextSize(20);
        title.setGravity(Gravity.CENTER);
        title.setMaxLines(2);
        LinearLayout.LayoutParams titleLayout = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        titleLayout.setMargins(0, inset, 0, inset);
        content.addView(title, titleLayout);

        SeekBar seekBar = new SeekBar(activity);
        content.addView(seekBar, new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT));
        LinearLayout times = new LinearLayout(activity);
        times.setOrientation(LinearLayout.HORIZONTAL);
        audioPosition = new TextView(activity);
        audioDuration = new TextView(activity);
        int textColor = activity.getColor(android.R.color.white);
        audioPosition.setTextColor(textColor);
        audioDuration.setTextColor(textColor);
        audioPosition.setText("0:00");
        audioDuration.setText("0:00");
        times.addView(audioPosition, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        audioDuration.setGravity(Gravity.END);
        times.addView(audioDuration, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        content.addView(times);

        Button playPause = new Button(activity);
        playPause.setAllCaps(false);
        playPause.setText(labelsVisible ? "Play" : "");
        playPause.setContentDescription("Play or pause audio");
        LinearLayout.LayoutParams playLayout = new LinearLayout.LayoutParams(
            ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        playLayout.gravity = Gravity.CENTER;
        playLayout.setMargins(0, inset, 0, 0);
        content.addView(playPause, playLayout);

        MediaPlayer player = new MediaPlayer();
        try {
            player.setDataSource(activity, uri);
        } catch (IOException | RuntimeException unavailable) {
            player.release();
            throw new IllegalStateException("Audio recording is unavailable.", unavailable);
        }
        player.setOnPreparedListener(prepared -> {
            if (audio != player) return;
            seekBar.setMax(Math.max(1, prepared.getDuration()));
            audioDuration.setText(formatTime(prepared.getDuration()));
            try {
                prepared.start();
                ended = false;
                playPause.setText(labelsVisible ? "Pause" : "");
                status = "{\"phase\":\"playing\",\"positionMs\":0,\"durationMs\":"
                    + prepared.getDuration() + ",\"rendered\":true}";
                handler.removeCallbacks(updatePosition);
                handler.post(updatePosition);
            } catch (IllegalStateException unavailable) {
                status = "{\"phase\":\"error\"}";
                playPause.setText(labelsVisible ? "Playback failed" : "");
            }
        });
        player.setOnCompletionListener(completed -> {
            if (audio != player) return;
            ended = true;
            handler.removeCallbacks(updatePosition);
            seekBar.setProgress(seekBar.getMax());
            audioPosition.setText(audioDuration.getText());
            playPause.setText(labelsVisible ? "Replay" : "");
            status = "{\"phase\":\"ended\",\"positionMs\":" + safeAudioDuration()
                + ",\"durationMs\":" + safeAudioDuration() + ",\"rendered\":true}";
        });
        player.setOnErrorListener((failed, what, extra) -> {
            if (audio != player) return true;
            ended = true;
            handler.removeCallbacks(updatePosition);
            status = "{\"phase\":\"error\"}";
            playPause.setText(labelsVisible ? "Playback failed" : "");
            return true;
        });
        seekBar.setOnSeekBarChangeListener(new SeekBar.OnSeekBarChangeListener() {
            @Override public void onProgressChanged(SeekBar bar, int progress, boolean fromUser) {
                if (fromUser && audio == player) {
                    try { player.seekTo(progress); } catch (IllegalStateException ignored) {}
                }
            }
            @Override public void onStartTrackingTouch(SeekBar bar) {}
            @Override public void onStopTrackingTouch(SeekBar bar) {}
        });
        playPause.setOnClickListener(view -> {
            if (audio != player) return;
            try {
                if (ended) {
                    player.seekTo(0);
                    ended = false;
                }
                if (player.isPlaying()) {
                    player.pause();
                    playPause.setText(labelsVisible ? "Play" : "");
                    status = "{\"phase\":\"paused\",\"positionMs\":" + safeAudioPosition()
                        + ",\"durationMs\":" + safeAudioDuration() + ",\"rendered\":true}";
                } else {
                    player.start();
                    playPause.setText(labelsVisible ? "Pause" : "");
                    handler.removeCallbacks(updatePosition);
                    handler.post(updatePosition);
                }
            } catch (IllegalStateException unavailable) {
                status = "{\"phase\":\"error\"}";
            }
        });
        playerDialog.setOnDismissListener(dismissed -> {
            if (dialog != playerDialog) return;
            handler.removeCallbacks(updatePosition);
            audio = null;
            audioSeekBar = null;
            audioPosition = null;
            audioDuration = null;
            audioPlayPause = null;
            dialog = null;
            status = "{\"phase\":\"closed\"}";
            try { player.stop(); } catch (IllegalStateException ignored) {}
            player.release();
        });
        dialog = playerDialog;
        audio = player;
        audioSeekBar = seekBar;
        audioPlayPause = playPause;
        status = "{\"phase\":\"opening\"}";
        playerDialog.setContentView(content);
        playerDialog.show();
        Window window = playerDialog.getWindow();
        if (window != null) window.setStatusBarColor(activity.getColor(R.color.castcorder_background));
        player.prepareAsync();
    }

    String status() {
        return status;
    }

    void close() {
        if (dialog != null) dialog.dismiss();
    }

    private Drawable backIcon(int size) {
        Drawable icon;
        try (InputStream released = activity.getAssets().open("real-controls/back.webp");
             InputStream pressed = activity.getAssets().open("real-controls/back-pressed.webp")) {
            Bitmap raised = BitmapFactory.decodeStream(released);
            Bitmap recessed = BitmapFactory.decodeStream(pressed);
            if (raised == null || recessed == null) throw new IOException("Could not decode playback icon");
            StateListDrawable states = new StateListDrawable();
            states.addState(new int[] {android.R.attr.state_pressed}, new BitmapDrawable(activity.getResources(), recessed));
            states.addState(new int[0], new BitmapDrawable(activity.getResources(), raised));
            icon = states;
        } catch (IOException missingArtwork) {
            icon = activity.getDrawable(android.R.drawable.ic_media_previous);
        }
        if (icon != null) icon.setBounds(0, 0, size, size);
        return icon;
    }

    private void updateStatus(String phase) {
        status = "{\"phase\":\"" + phase + "\",\"positionMs\":" + video.getCurrentPosition()
            + ",\"durationMs\":" + video.getDuration() + ",\"rendered\":" + rendered + "}";
    }

    private int safeAudioPosition() {
        try { return audio == null ? 0 : Math.max(0, audio.getCurrentPosition()); }
        catch (IllegalStateException unavailable) { return 0; }
    }

    private int safeAudioDuration() {
        try { return audio == null ? 0 : Math.max(0, audio.getDuration()); }
        catch (IllegalStateException unavailable) { return 0; }
    }

    private static String formatTime(int milliseconds) {
        int totalSeconds = Math.max(0, milliseconds) / 1000;
        int seconds = totalSeconds % 60;
        int minutes = (totalSeconds / 60) % 60;
        int hours = totalSeconds / 3600;
        return hours > 0 ? String.format(java.util.Locale.ROOT, "%d:%02d:%02d", hours, minutes, seconds)
            : String.format(java.util.Locale.ROOT, "%d:%02d", totalSeconds / 60, seconds);
    }
}
