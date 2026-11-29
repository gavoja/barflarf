#!/usr/bin/env bash
~/.local/share/android-sdk/platform-tools/adb devices -l
~/.local/share/android-sdk/platform-tools/adb -d install -r target/debug/apk/barflarf.apk