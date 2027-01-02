# Windows OpenXR preview

OpenXR is opt-in so desktop play sessions never auto-launch a VR runtime
unexpectedly. Enable it with `RUSTUDIO_ENABLE_OPENXR=1` before launching
Rustudio, for example in PowerShell:

```powershell
$env:RUSTUDIO_ENABLE_OPENXR = "1"
.\rustudio.exe
```

The Windows path uses the Khronos OpenXR loader, statically linked into the
executable, and the active runtime's `XR_KHR_opengl_enable` extension. Set the
desired OpenXR runtime in the headset software. A Quest connected through Link
can use the Meta PC runtime when it exposes the OpenGL extension. Runtime
support varies. Standalone Quest APK deployment is not included.

The current implementation renders each eye through wgpu, reads back RGBA
pixels, and uploads them to OpenXR OpenGL swapchains. This incurs substantial
latency. Head and controller grip poses are exposed to client Luau through
`VRService` and `UserInputService`. Quest buttons and thumbsticks use the
gamepad input path. Haptics, hand joints, native GPU interop, and full VR GUI
interaction remain to be implemented.

Startup and frame errors are printed to the console. Headset testing is
required to verify runtime compatibility and performance.
