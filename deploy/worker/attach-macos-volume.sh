#!/bin/sh
# Optional login and volume-attachment helper. It never creates a store, an
# image, or a mount point. An unavailable disk leaves the worker offline.
set -eu
umask 077
export PATH=/usr/bin:/bin:/usr/sbin:/sbin

state="$HOME/Library/Application Support/DevCoordinator2/WorkerStorage"
base="$HOME/.devcoordinator2"
root="$base/worker-data"
uid=$(id -u)
unavailable() {
    echo "The configured external worker storage is unavailable." >&2
    exit 1
}
field() { plutil -extract "$1" raw -o - - 2>/dev/null; }
info() { diskutil info -plist "$1" 2>/dev/null | field "$2"; }
uuid() {
    [ ! -L "$1" ] && [ -f "$1" ] &&
        [ "$(stat -f '%u:%Lp:%l:%z' "$1")" = "$uid:600:1:37" ] &&
        grep -Ex '[[:xdigit:]]{8}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{4}-[[:xdigit:]]{12}' "$1"
}
private() {
    [ -d "$1" ] && [ ! -L "$1" ] && [ "$(stat -f '%u:%Lp' "$1")" = "$uid:700" ]
}
matches_image() {
    # An attached image must contain the pinned APFS device. A volume name,
    # a filesystem type, or a matching size alone cannot identify its store.
    images=$(hdiutil info -plist) || return 1
    i=0
    while file=$(printf '%s' "$images" | field "images.$i.image-path"); do
        if [ "$file" = "$image" ]; then
            j=0
            while device=$(printf '%s' "$images" | field "images.$i.system-entities.$j.dev-entry"); do
                if [ "$device" = "$1" ]; then return 0; fi
                j=$((j+1))
            done
        fi
        i=$((i+1))
    done
    return 1
}

[ "$(uname -s)" = Darwin ] && [ "$uid" -ne 0 ] || unavailable
private "$state" && private "$base" || unavailable
external=$(uuid "$state/external.uuid") || unavailable
volume=$(uuid "$state/work.uuid") || unavailable
disk=$(info "$external" MountPoint) || unavailable
case "$disk" in /Volumes/?*) ;; *) unavailable ;; esac
[ "$(info "$disk" VolumeUUID)" = "$external" ] &&
    [ "$(info "$disk" Internal)" = false ] || unavailable
image="$disk/DevCoordinator2/Work.sparsebundle"
[ ! -L "$disk" ] && [ ! -L "$disk/DevCoordinator2" ] &&
    [ ! -L "$image" ] && [ -d "$image" ] && [ -w "$image" ] || unavailable
[ ! -L "$root" ] && [ -d "$root" ] || unavailable
if [ "$(stat -f %d "$root")" = "$(stat -f %d "$base")" ]; then
    # Even during login the resident cannot populate the internal disk.
    [ "$(stat -f '%u:%Lp:%Sf' "$root")" = "$uid:500:uchg" ] || unavailable
    # Check the listing's exit status. A privacy denial can yield no output.
    entries=$(ls -Aq "$root") || unavailable
    [ -z "$entries" ] || unavailable
    if ! device=$(info "$volume" DeviceNode); then
        hdiutil attach -quiet -noautoopen -nomount -owners on "$image" || unavailable
        device=$(info "$volume" DeviceNode) || unavailable
    fi
    matches_image "$device" &&
        [ "$(info "$device" VolumeUUID)" = "$volume" ] &&
        [ "$(info "$device" FilesystemType)" = apfs ] &&
        [ -z "$(info "$device" MountPoint || true)" ] || unavailable
    diskutil mount -mountOptions owners -mountPoint "$root" "$device" >/dev/null || unavailable
else
    device=$(info "$root" DeviceNode) || unavailable
    matches_image "$device" || unavailable
fi
private "$root" &&
    [ "$(info "$root" MountPoint)" = "$root" ] &&
    [ "$(info "$root" VolumeUUID)" = "$volume" ] &&
    [ "$(info "$root" GlobalPermissionsEnabled)" = true ] &&
    [ -f "$root/config.json" ] && [ ! -L "$root/config.json" ] || unavailable
