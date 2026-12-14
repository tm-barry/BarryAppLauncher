<p align="center">
	<img alt="logo" src="assets/icons/barryapplauncher.svg" width="256" height="256">
</p>

<h1 align="center">BarryAppLauncher</h1>

<p align="center">
	BarryAppLauncher is a lightweight app that seamlessly integrates AppImages into your desktop menu and lets you update them in-place.
</p>

## App List / App Info

Quickly view/update all registered AppImages. View info, unlock, register, and update single AppImages.

| App List | App Info |
|:--------:|:--------:|
| ![App List](assets/images/barryapplauncher-main.png) | ![App Info](assets/images/barryapplauncher-appinfo.png) |

## AppImage Updater

Supports updating AppImages that have releases exposed through a JSON API or static download link.

| JSON Updater | Static Updater |
|:------------:|:--------------:|
| ![JSON Updater](assets/images/barryapplauncher-appinfo-update-json.png) | ![Static Updater](assets/images/barryapplauncher-appinfo-update-static.png) |

## Preferences

### General
- Allows users to specify where registered AppImages are stored.
- Specify whether to move or copy AppImages when registering.
- BarryAppLauncher can register itself into the desktop menu.

### Updater
- Keep a backup of the previous version when updating AppImages.
- Allows setting headers used when updating. Useful for setting authorization headers for web APIs.

### Theme
- Choose System, Light or Dark from **View > Theme**.

| General Preferences | Updater Preferences |
|:-----------------:|:-----------------:|
| ![General Preferences](assets/images/barryapplauncher-preferences-general.png) | ![Updater Preferences](assets/images/barryapplauncher-preferences-updater.png) |

### CLI
```
Usage: ./barryapplauncher.appimage [options] [appimage]
Integrate and manage AppImages on your desktop

Options:
  -h, --help                    Displays help on commandline options.
  --help-all                    Same as --help.
  -v, --version                 Displays version information.
  -l, --list                    List all registered AppImages
  -t, --table                   Show table output
  -c, --columns <columns>       Columns to display (comma-separated):
                                name,version,path,description
  -i, --info <appimage_path>    Display info of appimage
  -u, --update <appimage_path>  Updates appimage
  -U, --update-all              Updates all appimages
  -f, --force                   Force update: show and allow selection of all
                                releases

Arguments:
  appimage                      AppImage file to open (optional)
```

## Build

BarryAppLauncher is written in Rust with the [Slint](https://slint.dev) UI toolkit.

```bash
cargo run --release
```

On Arch/CachyOS, install the toolchain with `sudo pacman -S rustup && rustup default stable`.

## Build AppImage

Builds inside an Ubuntu 22.04 Docker container so the AppImage runs on older distros:

```bash
./package_appimage.sh
```

## License

BarryAppLauncher is licensed under the MIT license.

[Jump to license](LICENSE)

If you distribute the AppImage, the included LICENSE file contains the full licenses for BarryAppLauncher and all third-party components.
