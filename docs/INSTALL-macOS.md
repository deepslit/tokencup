# Installing Tokencup on macOS

Tokencup for macOS is a **preview**: the automated tests pass, but nobody has used it day to day yet
([what is tested](PLATFORMS.md)). One download, `Tokencup_<version>_universal.dmg`, runs on Apple silicon and Intel
Macs.

Tokencup for macOS is signed ad hoc, not with an Apple Developer ID, and it is not notarized by Apple. The app is
complete and unchanged; macOS just can't tell who made it. So the first time you open a downloaded copy, macOS stops it
and asks you to confirm. You do this once for each copy you download.

## Install

1. Open the downloaded `.dmg` and drag **Tokencup** into **Applications**. Start it from there, not from the disk
   image: a copy that runs from the disk image or from the Downloads folder can't update itself.
2. Open Tokencup from Applications. macOS says it can't verify that the app is free of malware, and offers only
   **Done** and **Move to Trash**. Click **Done**.
3. Open **System Settings → Privacy & Security** and scroll down to **Security**. Next to the message that Tokencup was
   blocked, click **Open Anyway**, then confirm with your password or Touch ID.
4. Open Tokencup again and click **Open** in the last question.

The **Open Anyway** button appears for about an hour after step 2. If it is gone, open the app once more and go back to
the settings.

Since macOS 15 (Sequoia) this is the only way: Control-click (or right-click) → **Open** no longer skips
the check. On macOS 14 and earlier, Control-click the app in Applications, choose **Open**, and confirm.

## In the terminal instead

Removing the download mark has the same effect as **Open Anyway**:

```sh
xattr -dr com.apple.quarantine /Applications/Tokencup.app
```

Use this only for a copy you downloaded from Tokencup's own release pages.

## Questions macOS may ask later

- **Local network**: asked when you turn on device sync. Tokencup uses it only to find your own devices and sync usage
  summaries with them. Without it, sync finds no devices.
- **Keychain**: asked when Tokencup reads Claude Code's login to show its quota. Choose **Always Allow** so it doesn't
  ask again at every check. API keys you add are kept in your Keychain too.
- **Documents, Desktop or Downloads**: asked when one of your projects is in such a folder.

## Updates

Tokencup installs updates by itself: it tells you about a new version, and **Update now** replaces the app in
Applications and opens it again. It verifies every update with its own signature before installing it, independent of
the macOS signature, and an update installed this way needs no **Open Anyway**. If your account can't write to
Applications, macOS asks for an administrator's password.

A new version downloaded from the release pages instead needs **Open Anyway** once again. Because the ad hoc signature
changes with every version, macOS may also ask for **Keychain** access again after an update.
