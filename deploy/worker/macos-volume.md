# Mount a macOS worker volume

The optional [attachment helper](attach-macos-volume.sh) runs as the same
logged-in user as the worker. Use it with one previously provisioned APFS
sparse bundle on an external disk. It never formats a disk, migrates a job
or starts a second worker. Both SSH and the LaunchAgent need access to the
disk. The existing worker installer and RPC command stay unchanged.

1. Follow the [worker storage checklist](../../docs/execution-hosts.md#put-remote-work-on-a-dedicated-disk).
   Put the image at `DevCoordinator2/Work.sparsebundle` on the external
   filesystem. Mount it at a private staging directory with
   `hdiutil attach -noautoopen -owners on -mountpoint`. Keep its root
   owned by the SSH user with mode `0700`. Verify executable files, hard
   links, and permissions before copying the idle store into its root.
2. Keep the helper and its two pins under
   `~/Library/Application Support/DevCoordinator2/WorkerStorage`, mode
   `0700`. Install the reviewed script as `attach-macos-volume.sh`, mode
   `0700`. Record the external filesystem's volume UUID in `external.uuid`
   and the APFS volume's UUID in `work.uuid`. For each mounted filesystem
   read `diskutil info -plist "$mount" | plutil -extract VolumeUUID raw -o - -`.
   Save each as a new private regular file, mode `0600`, with exactly one UUID
   and its line feed. Keep the pins outside the image and outside Git.
3. After comparing the copy, detach the staged image. Keep the original
   directory privately under a separate name. Create the empty directory
   `~/.devcoordinator2/worker-data` with mode `0500` and set `chflags uchg`
   on that empty directory. Verify it is unwritable before loading the
   attachment helper. The helper resolves the external disk by UUID and
   checks that the expected APFS device belongs to that exact image.
4. Install a user LaunchAgent named `org.devcoordinator2.worker-volume`
   in `~/Library/LaunchAgents`. Use `/bin/sh` and the absolute path of
   the helper as its two program arguments. Set `RunAtLoad` and
   `StartOnMount` to true. Use a ten-second throttle. Load it in the
   existing GUI domain and check its exit status. It exits after verifying
   the mount. The worker's separate LaunchAgent keeps the resident running.
5. Before starting the resident, compare the mounted store with the saved
   copy. Check that the volume reports ownership enabled and has the
   expected UUID, independent device and capacity. Confirm the worker
   identity again through SSH and the controller before resuming.

If mounting fails, inspect the attached disk, both pins, the user account's
volume access and the LaunchAgent exit status. Never clear the immutable
guard to make an offline worker start. To undo a move, drain and stop the
worker, unload the attachment agent and reconcile **all new records and
uncollected results** from the mounted store. Detach the image and verify
the guard is on the original filesystem and empty. Only then clear its
immutable flag and restore the verified current store. A pre-move copy
alone is stale once the worker has accepted new work.
