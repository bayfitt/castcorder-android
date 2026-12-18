# Castcorder desktop preview

From the Castcorder checkout, run `python3 android/dev/preview.py` and open
[the local preview](http://127.0.0.1:8768). The preview serves the Android
WebView's actual UI assets and simulates the room service so its screens can
be edited without a phone session.

1. Click **Pick element**, then click the button, dot, dialog, or other
   element in the preview.
2. Check the highlighted element and source location. Type the change and
   click **Send edit**. The local queue runs one Codex edit at a time.
3. Watch the preview and edit status. Linked stylesheets update in place.
   HTML and JavaScript changes reload the preview.

The command uses your existing Codex CLI login. Add `--port` for another
loopback port, `--model` to change models, or `--assets` for a disposable
copy of the app assets.
The desktop simulator and picker live outside the Android packaging tree.
