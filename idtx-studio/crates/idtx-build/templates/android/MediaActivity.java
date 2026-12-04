// SPDX-License-Identifier: Apache-2.0 OR MIT
package com.idtx.runtime;

import android.Manifest;
import android.app.NativeActivity;
import android.content.pm.PackageManager;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioManager;

/** Permission/UI and lifecycle bridge; PCM stays on native audio threads. */
public final class MediaActivity extends NativeActivity {
    private static final int RECORD_REQUEST = 410;
    private volatile boolean requesting;
    private volatile boolean requested;
    private volatile boolean paused = true;
    private AudioManager manager;
    private AudioFocusRequest focus;
    private static native void idtxAudioLifecycle(boolean suspended);

    public int idtxAudioPermissionStatus() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) return 2;
        return requested || getPreferences(MODE_PRIVATE).getBoolean("idtx_audio_requested", false) ? 3 : 1;
    }

    public void idtxRequestAudioPermission() {
        runOnUiThread(() -> {
            if (requesting || idtxAudioPermissionStatus() == 2) return;
            requesting = true;
            requested = true;
            getPreferences(MODE_PRIVATE).edit().putBoolean("idtx_audio_requested", true).apply();
            requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, RECORD_REQUEST);
        });
    }

    @Override public void onRequestPermissionsResult(int requestCode, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(requestCode, permissions, results);
        if (requestCode == RECORD_REQUEST) requesting = false;
    }

    @Override protected void onResume() {
        super.onResume();
        paused = false;
        manager = (AudioManager)getSystemService(AUDIO_SERVICE);
        focus = new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
            .setAudioAttributes(new AudioAttributes.Builder().setUsage(AudioAttributes.USAGE_GAME)
                .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC).build())
            .setOnAudioFocusChangeListener(change -> idtxAudioLifecycle(paused || change != AudioManager.AUDIOFOCUS_GAIN))
            .build();
        idtxAudioLifecycle(manager.requestAudioFocus(focus) != AudioManager.AUDIOFOCUS_REQUEST_GRANTED);
    }

    @Override protected void onPause() {
        paused = true;
        idtxAudioLifecycle(true);
        if (manager != null && focus != null) manager.abandonAudioFocusRequest(focus);
        super.onPause();
    }
}
