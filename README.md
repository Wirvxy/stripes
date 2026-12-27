<img src="docs/images/icon.png" width="96" alt="">

# Stripes

See and control your Windows PC from your iPhone or Android phone: at home over Wi-Fi, or from another city over a VPN.

The PC and the phone talk directly over one encrypted connection. Stripes has no account and no server of its own.

| PC, ready | PC, connected |
|---|---|
| <img src="docs/images/pc-ready.jpg" width="240" alt="The Stripes window waits for a phone"> | <img src="docs/images/pc-connected.jpg" width="240" alt="The Stripes window while a phone is connected"> |

| iPhone, first start | iPhone, connected | Android, first start | Android, connected |
|---|---|---|---|
| <img src="docs/images/iphone-start.jpg" width="160" alt="The iPhone app asks for the first PC"> | <img src="docs/images/iphone-connected.jpg" width="160" alt="The iPhone app with a picture, the keyboard and statistics"> | <img src="docs/images/android-start.jpg" width="160" alt="The Android app asks for the first PC"> | <img src="docs/images/android-connected.jpg" width="160" alt="The Android app with a picture and the keyboard"> |

The phone pictures come from automatic tests on simulated phones. The coloured squares are the test picture; with your PC, you see your desktop there.

> **This is an early test version.** It has been tested on different laptops with Intel Iris Xe graphics and works normally.
> The Android app is the newest part and has been used on few phones so far. Please read [Known problems](#known-problems) first, and [tell us what happens](#tell-us-how-it-went).

## What you need

- A 64-bit PC with Windows 10 or later. A graphics chip with a hardware H.264 encoder is best, but not required.
- One of these:
  - an Android phone with Android 8 or later
  - an iPhone or iPad with iOS 16 or later, and a way to sign apps for it, such as Feather, AltStore or Sideloadly. Stripes is not in the App Store.

## Install

Download `Stripes.exe` for the PC, and `Stripes.apk` for Android or `Stripes.ipa` for the iPhone, from the [latest release](../../releases/latest).

### 1. On the PC

1. Put `Stripes.exe` in a folder where it can stay, such as `C:\apps`, and open it. There is nothing to install.
2. Windows may warn that it doesn't know the program, because the file has no paid certificate. If you trust it, choose
   **More info**, then **Run anyway**. You can also [build it yourself](#build-it-yourself).
3. When Windows Firewall asks, allow **private networks** only.

### 2. On the phone

**Android**

1. Open `Stripes.apk` on the phone. Android asks you to allow installing apps from the browser or file app you opened it with.
2. Google Play Protect may warn you, because Stripes is not from the Play Store. Only continue if you trust it.

**iPhone**

1. Sign `Stripes.ipa` with your signing app and install it. With a free Apple ID it has to be signed again every 7 days.
2. Open it and allow the camera and the local network when it asks.

### 3. Connect them

1. On the PC, choose **Show pairing code**. The window still speaks of an iPhone in places; Android works the same way.
2. On the phone, tap **Scan the code** and point the camera at it. From then on, one tap on the PC's name connects.
3. To add another PC later, tap **+** on the iPhone or **Add another PC** on Android.

> **The pairing code gives full control of your PC.** Don't share it, photograph it or post it in a bug report. If somebody may have seen
> it, choose **Replace code**. Every phone paired before is cut off at once.

## Use it

| On the phone | On the PC |
|---|---|
| Move one finger | Moves the pointer, like a trackpad |
| Tap | Click |
| Tap with two fingers | Right click |
| Drag with two fingers | Scroll |
| Double-tap and hold | Drag |
| Pinch | Zooms the picture on the phone |

The buttons at the top open the keyboard, change how touch works, show statistics and disconnect. If you'd rather point where you touch, change
**One finger** in the settings. To let a phone watch only, clear **Phone can use mouse and keyboard** on the PC.

To control programs that run as administrator, start Stripes as administrator too.

## From another network or city

1. Install [Tailscale](https://tailscale.com/download) on the PC and the phone, and sign in to the same account on both.
2. In Stripes on the PC, the bottom of the window now shows a **VPN** address.
3. Choose **Show pairing code** and scan it again, so that the phone learns that address.

If Tailscale can connect the two directly, only the distance adds delay. Mobile networks often don't allow that. Then everything goes
through a relay, which works but feels slower: about 115 ms there and back in our test.

Do not open or forward a port on your router.

## If something goes wrong

| What you see | Try this |
|---|---|
| "Your PC is not answering" | Check that Stripes is open on the PC and that both are on the same Wi-Fi. Then scan the code again, because the PC's address may have changed. |
| The same Wi-Fi, but still no answer | Public Wi-Fi often keeps devices apart. Use Tailscale or the phone's hotspot. |
| The screen flickers or goes black | Close Stripes, restart the PC and use safe mode from then on. |
| The picture is slow | Turn on **Show statistics** in the app's settings to see where the time goes. |

**Safe mode** leaves the graphics chip's video encoder alone and sends 30 pictures a second:

```powershell
C:\apps\Stripes.exe --software
```

More help: [Troubleshooting](docs/TROUBLESHOOTING.md). Its commands use the name `pc-remote-host.exe`; if your file is `Stripes.exe`, write that instead.

## Known problems

- **Graphics driver:** during development, the Intel driver on our test laptop stopped responding, and the screen flickered until a restart.
  We don't know the cause and can't rule out Stripes. It now stops after repeated driver failures and switches to safe mode. If the PC matters to
  you, start with safe mode, and save your work first.
- **Few devices tested:** NVIDIA and AMD graphics are untested. So are PCs with several screens.
- **No sound:** Stripes sends the picture only.

## How fast is it?

Measured on 27 December 2026 with a real screen and an iPhone on a fast local connection, over a 49-second session: the PC took about 5.5 ms per
picture and the way to the phone about 1.5 ms, with no lost packets. The time the iPhone needs to decode and show a picture comes on top.
The delay of the Android app hasn't been measured on a real phone yet. **Show statistics** shows it on yours.

## Tell us how it went

Open an [issue](../../issues/new) and say:

- your Windows version, graphics chip and phone model
- how the two were connected: Wi-Fi, hotspot or Tailscale
- what worked, what didn't, and when

A log helps. Read it before you attach it. It never contains the pairing code, but it does name your graphics chip and network addresses:

```powershell
explorer "$env:LOCALAPPDATA\PC Remote\logs"
```

**Never attach a crash dump or a picture of the pairing code.** A dump can contain the key to your PC.

## Build it yourself

The PC program needs [Rust](https://rustup.rs) and the Visual Studio C++ build tools:

```powershell
cargo build --release -p pc-remote-host
```

The result is `target\release\pc-remote-host.exe`, the same program as `Stripes.exe`.

The iPhone app can only be built on a Mac. If you don't have one, fork this project and run **Build and test** under **Actions**: GitHub's Macs
build it and leave the `.ipa` with the finished run.

The Android app can be built on Windows (in Git Bash), Linux or a Mac. It needs JDK 17, Rust, and the Android SDK with platform 35,
build tools 35.0.0 and NDK 28.2.13676358. `ANDROID_HOME` has to point to the SDK:

```bash
rustup target add aarch64-linux-android armv7-linux-androideabi x86_64-linux-android
bash scripts/android/build_core.sh
cd android && bash gradlew assembleDebug
```

The result is `android/app/build/outputs/apk/debug/app-debug.apk`. It is signed with your own test key, so uninstall the released Stripes first.

| Folder | Contents |
|---|---|
| `crates/host` | The PC program, in Rust |
| `crates/proto` | The connection, described in [PROTOCOL.md](PROTOCOL.md) |
| `crates/mockhost` | A stand-in PC for tests |
| `ios` | The iPhone app, in Swift, and its tests |
| `android` | The Android app: `core` in Rust for everything that has to be fast, thin screens in Kotlin |
| `scripts` | Builds, tests and benchmarks |

Some file names still say `pc-remote`, the project's first name.

## License

[MIT](LICENSE). You may use, change and share Stripes, as long as you keep the license text with it.
The Android app reads QR codes with [ZXing](https://github.com/zxing/zxing), which has the Apache License 2.0.
