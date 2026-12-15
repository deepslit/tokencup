# Installing Tokencup on macOS

Tokencup for macOS is signed ad hoc, not with an Apple Developer ID, and it is not notarized by Apple. The app is
complete and unchanged; macOS just can't tell who made it. So the first time you open a downloaded copy, macOS stops it
and asks you to confirm. You do this once for each copy you download.

## Install

1. Open the downloaded `.dmg` and drag **Tokencup** into **Applications**.
2. Open Tokencup from Applications. macOS says it can't verify that the app is free of malware, and offers only
   **Done** and **Move to Trash**. Click **Done**.
3. Open **System Settings → Privacy & Security** and scroll down to **Security**. Next to the message that Tokencup was
   blocked, click **Open Anyway**, then confirm with your password or Touch ID.
4. Open Tokencup again and click **Open** in the last question.

The **Open Anyway** button appears for about an hour after step 2. If it is gone, open the app once more and go back to
the settings.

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

Tokencup checks for updates and verifies each one with its own signature before installing it, independent of the
macOS signature. An update installed from inside Tokencup carries no download mark, so macOS does not ask again.
