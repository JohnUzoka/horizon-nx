#!/bin/sh
# Prepares Horizon's Switch game files from your own Minecraft: Java Edition 26.3.
# Shipped as Prepare.command (macOS, double-click) and prepare.sh (Linux: sh prepare.sh).
# Extra options go to horizon-prepare.
cd "$(dirname "$0")" || exit 1
# The 26.3 server jar research-lock.json pins; horizon-prepare checks its hash.
url=https://piston-data.mojang.com/v1/objects/33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c/server.jar

finish() {
    # A double-clicked window may close before the message is read.
    if [ -t 0 ]; then
        printf '\nPress Return to close. '
        read -r _
    fi
    exit "$1"
}

# macOS blocks the downloaded program until its quarantine mark is gone.
command -v xattr >/dev/null 2>&1 && xattr -dr com.apple.quarantine . 2>/dev/null

if [ ! -f server.jar ]; then
    echo "The Minecraft 26.3 server jar (62 MB) is needed. It is downloaded from Mojang;"
    echo "downloading it accepts the Minecraft EULA: https://aka.ms/MinecraftEULA"
    printf 'Download it now? [y/N] '
    read -r answer
    case $answer in
        [yY]*) ;;
        *)
            echo "Nothing done. You can also put server.jar in this folder yourself."
            finish 1
            ;;
    esac
    if command -v curl >/dev/null 2>&1; then
        curl -fL -o server.jar.part "$url"
    else
        wget -O server.jar.part "$url"
    fi && mv server.jar.part server.jar || {
        echo "The download failed. Check your connection and run this again."
        finish 1
    }
fi

if ./horizon-prepare --prepare --complete --server-jar server.jar --output resources "$@"; then
    echo
    echo "Done. Copy the CONTENTS of the 'resources' folder into switch/horizon/resources/"
    echo "on the SD card, so horizon-resources.json sits directly inside it."
    finish 0
fi
echo
echo "It did not finish. The line starting 'error:' above says why; README.txt lists the usual fixes."
finish 1
