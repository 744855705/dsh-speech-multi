# IBus engine (Phase 4)

`dsh_speech_ime.py` is a thin IBus front-end for GNOME. It forwards the trigger key over the
same local socket as the fcitx5 addon and commits text returned by the Node helper. It needs
`python3-gi`, `ibus` and the package's `/usr/share/ibus/component/dsh-speech-ime.xml`.

This source has not been run here: IBus is not installed in this environment. It is included so
GNOME support does not need a second engine implementation; validate it on an IBus desktop before
calling it supported.
