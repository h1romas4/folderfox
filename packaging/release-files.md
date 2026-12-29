
### Which file to download

| File | For |
|---|---|
| `folderfox-@TAG@-windows-x64-setup.exe` | Windows (x64), installer: take this one |
| `folderfox-@TAG@-windows-x64.zip` | Windows (x64), portable |
| `folderfox-@TAG@-windows-arm64-setup.exe` | Windows on ARM, installer |
| `folderfox-@TAG@-windows-arm64.zip` | Windows on ARM, portable |
| `folderfox-@TAG@-x86_64.AppImage` | Linux (x86_64), one file |
| `folderfox-@TAG@-aarch64.AppImage` | Linux on ARM (aarch64), one file |
| `folderfox-@TAG@-linux-x64.tar.gz` | Linux (x64), with an install script |
| `folderfox-@TAG@-linux-arm64.tar.gz` | Linux on ARM (arm64), with an install script |
| `folderfox_@VERSION@_amd64.deb` | Linux (x64), Debian/Ubuntu package |
| `folderfox_@VERSION@_arm64.deb` | Linux on ARM (arm64), Debian/Ubuntu package |
| `folderfox-@VERSION@-1.x86_64.rpm` | Linux (x64), Fedora/RHEL/openSUSE package |
| `folderfox-@VERSION@-1.aarch64.rpm` | Linux on ARM (arm64), Fedora/RHEL/openSUSE package |
| `FolderFox-@VERSION@-macos-arm64-adhoc.dmg` | macOS (Apple Silicon M1–M4), disk image (ad-hoc signed preview) |
| `FolderFox-@VERSION@-macos-arm64-adhoc.zip` | macOS (Apple Silicon M1–M4), zipped `.app` bundle (ad-hoc signed preview) |

The macOS builds are ad-hoc signed (`codesign --sign -`) rather than Developer ID notarized. After copying `FolderFox.app` to `/Applications`, clear the quarantine flag once if Gatekeeper blocks it: `xattr -dr com.apple.quarantine /Applications/FolderFox.app`.

You do not need the rest. FolderFox itself loads the `.minisig` signatures to check its updates (Windows and Linux). Plugins have releases of their own (`plugin-<name>-v<version>`); FolderFox installs and updates them from Settings → Plugins.
