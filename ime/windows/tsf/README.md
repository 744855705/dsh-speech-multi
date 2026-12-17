# Windows TSF text service

`tsf-service.cpp` is the second step of route C. It is a COM in-proc server implementing
`ITfTextInputProcessor`, `ITfThreadMgrEventSink` and `ITfKeyEventSink`, registering a zh-CN
language profile, and forwarding the trigger key to the same Node helper named pipe as the tray
helper.

The service creates a hidden top-level window on the TSF UI thread. A 100 ms timer polls the helper
pipe with `PeekNamedPipe`; because that callback runs on the UI thread, committed text can be
inserted with a synchronous `ITfEditSession` using `ITfInsertAtSelection`, without cross-apartment
marshaling. `DllRegisterServer` registers the COM class, the language profile (with a fallback to
the legacy `ITfInputProcessorProfiles` API), and the keyboard TIP category.

Known limits of this first TSF step:

- Preview mode has no composition UI yet. With auto-commit off the helper still waits for
  confirm/cancel, but the text is not visible in the TSF path; use the SendInput tray path for
  preview mode until composition lands. Auto-commit is the default and works through TSF.
- The global trigger key must be forwarded while this TIP is active; the always-on global hotkey
  stays with the tray helper.
- The TSF source was compiled and linked against Wine's Win32/TSF headers on the Linux host only.
  It has not been built with the Windows SDK or loaded into a Windows application. Treat it as
  code-complete but unverified on Windows.
