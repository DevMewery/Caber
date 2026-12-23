package dev.mewery.caber;

import android.Manifest;
import android.app.AlertDialog;
import android.app.NativeActivity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.net.Uri;
import android.os.Bundle;
import android.provider.Settings;
import android.text.InputType;
import android.view.WindowManager;
import android.view.inputmethod.EditorInfo;
import android.widget.EditText;

public final class CaberActivity extends NativeActivity {
    static { System.loadLibrary("caber_android"); }
    private static native void audioState(int state);
    private static native void edited(int field, String value, boolean send);
    private boolean resumed;
    private boolean asked;

    private boolean allowed() {
        return checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED;
    }

    @Override protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        asked = getPreferences(MODE_PRIVATE).getBoolean("asked", false);
        if (!allowed() && !asked) requestMic();
    }

    public void requestMic() {
        runOnUiThread(() -> {
            if (allowed()) {
                if (resumed) audioState(2);
            } else if (asked && !shouldShowRequestPermissionRationale(Manifest.permission.RECORD_AUDIO)) {
                startActivity(new Intent(Settings.ACTION_APPLICATION_DETAILS_SETTINGS,
                        Uri.parse("package:" + getPackageName())));
            } else {
                asked = true;
                getPreferences(MODE_PRIVATE).edit().putBoolean("asked", true).apply();
                requestPermissions(new String[]{Manifest.permission.RECORD_AUDIO}, 42);
            }
        });
    }

    @Override public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(code, permissions, results);
        if (code == 42 && resumed) audioState(allowed() ? 2 : 1);
    }

    @Override protected void onResume() {
        super.onResume();
        resumed = true;
        audioState(allowed() ? 2 : 1);
    }

    @Override protected void onPause() {
        resumed = false;
        audioState(0);
        super.onPause();
    }

    // NativeActivity lacks an editable InputConnection for composing IMEs.
    public void edit(int field, String initial) {
        runOnUiThread(() -> {
            if (isFinishing() || isDestroyed()) return;
            EditText input = new EditText(this);
            boolean chat = field == 5;
            input.setSingleLine(true);
            input.setInputType(InputType.TYPE_CLASS_TEXT | (field == 2
                    ? InputType.TYPE_TEXT_VARIATION_PASSWORD : InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS));
            input.setText(initial);
            input.setSelection(initial.length());
            input.setImeOptions(chat ? EditorInfo.IME_ACTION_SEND : EditorInfo.IME_ACTION_DONE);
            AlertDialog dialog = new AlertDialog.Builder(this).setView(input)
                    .setPositiveButton(chat ? "Send" : "OK",
                        (d, which) -> edited(field, input.getText().toString(), chat))
                    .setNegativeButton(android.R.string.cancel, null).create();
            input.setOnEditorActionListener((view, action, event) -> {
                if (action == EditorInfo.IME_NULL && event != null) {
                    if (event.getKeyCode() != android.view.KeyEvent.KEYCODE_ENTER) return false;
                    if (event.getAction() != android.view.KeyEvent.ACTION_DOWN) return true;
                } else if (action != EditorInfo.IME_ACTION_SEND && action != EditorInfo.IME_ACTION_DONE) return false;
                edited(field, input.getText().toString(), chat);
                dialog.dismiss();
                return true;
            });
            dialog.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE);
            input.requestFocus();
            dialog.show();
        });
    }
}
