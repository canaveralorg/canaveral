# macOS desktop image

This is how an operator prepares a macOS disk whose clones start the
[assigned guest helper](MacGuestHelper.md). The scripts are in
`tools/macos-image`. The procedure comes from release 0.9 and no clone has been
booted from it on record. The new Apple driver installs macOS from a restore
image itself, see [macOS install and slot recovery](../../docs/core/macos-guests.md);
it does not attach launch media yet, so it cannot use this image's helper today.

The image cannot be built on a hosted runner. It needs an Apple silicon Mac that
can run macOS guests, installation stops at Setup Assistant, and privacy
permissions must be granted inside the guest.

## Inputs

| Input | Source |
| --- | --- |
| Apple silicon Mac with macOS 26 or later | The build host |
| IPSW restore image for macOS 26 or later | Apple. `CanaveralVMRunner restore-image` prints the URL, version and build of the latest image this Mac supports. Record its SHA-256. |
| Guest bundle `canaveral-assigned-guest-macos-arm64.tar.gz` | `CANAVERAL_SIGNING_IDENTITY=<identity> bash tools/macos-image/build-guest-app.sh OUTPUT_DIR`. The screen-recording and accessibility grants follow the app's signature, so use a stable identity. Rebuilding an ad-hoc signed app voids them. |

Apple's macOS license limits how many macOS virtual machines may run on one Mac.

## Prepare the image

1. Create a build VM with the **Canaveral Machines** app
   (`VirtualMachines/script/build_and_run.sh`). Choose macOS and the IPSW, at
   least 4 vCPUs and 8 GiB memory, and the disk size every clone starts with.
2. Complete Setup Assistant. Create one administrator account for the desktop
   session. Do not sign in with an Apple Account. Leave FileVault off, because
   automatic login requires it.
3. In **System Settings → General → Sharing**, keep Remote Login, Screen Sharing
   and Remote Management off.
4. Copy the guest bundle into the guest, extract it and run
   `sudo sh install-guest.sh` from its directory. It installs
   `/Applications/Canaveral Assigned Guest.app` and
   `/Library/LaunchAgents/app.canaveral.assigned-guest.plist`. Do not install the
   manual `Canaveral Guest` app, which keeps a reusable credential in the login
   Keychain.
5. In **Privacy & Security**, allow **Screen Recording** and **Accessibility** for
   Canaveral Assigned Guest. Add the app with **+** if it is not listed.
6. In **Users & Groups**, turn on automatic login for the desktop account. In
   **Lock Screen**, set **Require password after screen saver begins or display is
   turned off** to **Never**, and run `sudo pmset -a sleep 0 displaysleep 0`.
7. Run `sudo sh check-image.sh` from the bundle directory. It must print
   `Image identity check passed`. It fails when:
   - the manual helper, its LaunchAgent, its Keychain item or its state in a
     user's Application Support is present;
   - there are SSH host keys or `authorized_keys`;
   - sshd, Screen Sharing, File Sharing or Remote Apple Events is not disabled,
     or Remote Management is on;
   - FileVault is on, automatic login is off or Setup Assistant has not finished;
   - the screen lock is on, or system or display sleep is not 0;
   - the assigned helper or its LaunchAgent is missing or invalid.

   If it reports sshd or Screen Sharing as not disabled while the Sharing settings
   show them off, record it with
   `sudo launchctl disable system/com.openssh.sshd` or
   `sudo launchctl disable system/com.apple.screensharing` and check again.
8. Shut the guest down from the Apple menu. Do not boot it again before export;
   every later change becomes part of every clone. Without launch media the helper
   stops at startup and leaves only its empty service lock, which the check allows.
9. From the build VM's folder in the Canaveral Machines storage location
   (`~/Library/Application Support/Canaveral Machines` by default), copy these
   files into a new image directory:

   | Build VM file | Image directory file |
   | --- | --- |
   | `disk.img` | `disk.raw` (`cp -c` makes an APFS clone) |
   | `auxiliary.bin` | `auxiliary.bin` |
   | `hardware.bin` | `hardware-model.bin` |

   Do not copy `identity.bin`; every clone needs its own machine identifier. Make
   the files private (`chmod 600`) and record their SHA-256 values.

## What clones share

Every clone has the same local administrator account and the same automatic-login
password, because macOS stores that password in the image. The image check is a
snapshot: an administrator inside a clone can turn a remote service back on. If
the shared password is disclosed, such a clone is exposed to every guest that can
reach it on the host's NAT network. Rotating the password for each clone, or
isolating clones from each other, is not implemented.

The helper credential, the TLS key and the launch identity are unique to a
launch. They arrive on its launch media, not in the image.
