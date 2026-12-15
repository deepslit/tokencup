# Installing Tokencup on Linux

Tokencup for Linux is a **preview**: the automated tests pass, but nobody has used it day to day yet
([what is tested and the known limits](PLATFORMS.md#linux)). It is built for x86_64 on Ubuntu 22.04 and runs on that
release, later ones, and other distributions of the same age or newer.

There are two downloads. Only the AppImage installs updates by itself.

## AppImage

1. Download `Tokencup_<version>_amd64.AppImage` and keep it in a folder of your own, such as `~/Applications`. An
   update replaces this file, so it must stay where you can write to it.
2. Install FUSE 2, which AppImages need to start:
   - Ubuntu 22.04, Debian 12: `sudo apt install libfuse2`
   - Ubuntu 24.04 and later: `sudo apt install libfuse2t64`
   - Fedora: `sudo dnf install fuse-libs`
3. Make it executable and start it:

   ```sh
   chmod +x Tokencup_*_amd64.AppImage
   ./Tokencup_*_amd64.AppImage
   ```

Without FUSE, `./Tokencup_*_amd64.AppImage --appimage-extract-and-run` starts it too, a little slower.

## Debian package

For Debian, Ubuntu and their derivatives:

```sh
sudo apt install ./Tokencup_<version>_amd64.deb
```

A deb copy doesn't update itself. When there is a new version, Tokencup tells you and **Update now** becomes
**Open download page**. Install the new package the same way.

## Tray and keys

- The tray icon needs a desktop that shows tray icons. On GNOME, that is the AppIndicator extension, which Ubuntu turns
  on by default.
- Keys of manually added providers are kept in the Secret Service (GNOME Keyring, KWallet). Without a running, unlocked
  one they can't be saved, and the form says so.
