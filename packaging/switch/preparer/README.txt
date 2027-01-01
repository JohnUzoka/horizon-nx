Horizon preparer for Minecraft Java Edition 26.3 (Horizon for Switch)
=====================================================================

Builds the Switch game files from your own copy of Minecraft. It contains none
of Minecraft's code or assets. Use this one: the latest preparer from upstream
Horizon makes files for a newer Minecraft, which the Switch build refuses.

You need Minecraft Java Edition 26.3, installed and played once from the
official launcher (it also downloads the Java the preparer uses).

Run it (unpack the whole folder first)

  Windows:  double-click Prepare.bat
            If Windows says it protected your PC: More info, then Run anyway.

  macOS:    right-click Prepare.command and choose Open.
            If macOS still blocks it: System Settings, Privacy & Security,
            Open Anyway.

  Linux:    sh prepare.sh

The first run asks to download the 26.3 server jar (62 MB) from Mojang. It takes
a few minutes and makes a "resources" folder here.

Put it on the Switch
  Copy the CONTENTS of the resources folder to switch/horizon/resources/ on the
  SD card, so horizon-resources.json sits directly inside it.

If it stops with an error
  Add options when you run the script from a terminal, for example
  Prepare.bat --minecraft-dir PATH   or   sh prepare.sh --minecraft-dir PATH

  Launcher somewhere else?  --minecraft-dir PATH   (the .minecraft folder)
  Prism / MultiMC?          --prism-dir PATH
  No Java found?            install Java 25 (adoptium.net), add --java-home PATH
  No server download?       get it yourself and save it here as server.jar:
    https://piston-data.mojang.com/v1/objects/33680f5f2ac32864d6d7cf5e56a705fdb3e05f4c/server.jar
