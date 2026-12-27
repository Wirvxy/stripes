# If something goes wrong

Paste the commands on this page into PowerShell: open the Start menu, type `PowerShell`, press Enter.

## The screen flickers or goes black

1. Close Stripes.
2. Write down the time, to the minute if you can. It helps to find the right lines in the log.
3. Restart the PC, even if the picture has come back.
4. Start Stripes like this:

   ```powershell
   C:\apps\pc-remote-host.exe --software
   ```

With `--software` the processor compresses the video instead of the graphics chip. That gives at most 30 pictures a
second and keeps the processor busier. The pictures of the screen still come from the graphics driver, so if the
screen flickers again, close Stripes, restart the PC and leave Stripes off until the cause is found.

This shows whether Windows had to restart the graphics driver, and when:

```powershell
Get-WinEvent -FilterHashtable @{LogName='System'; ProviderName='Display'; Id=4101} -MaxEvents 5 | Format-List TimeCreated, Message
```

"No events were found" is good news.

## The logs

Stripes writes one file per start and keeps the last ten. This opens their folder:

```powershell
explorer "$env:LOCALAPPDATA\PC Remote\logs"
```

While a phone is connected, there is a line about every 10 seconds. It says how long the PC took for each picture and how
the connection was. All times are in microseconds, so 5000 is 5 ms. In `network round trip 5000/9000/20000`, half of the
trips to the phone and back took less than the first number, and 95 % less than the second. The third is the slowest.

The logs never contain the pairing code. They do name your version of Windows, your graphics chip and its driver.

## Crash dumps: never share them

If Windows is set up to keep crash dumps, they are in `%LOCALAPPDATA%\CrashDumps` or a folder inside it. A dump is a
copy of the program's memory. It can contain **the pairing key, which gives full control of this PC, and what was on
your screen**. Do not send one to anybody and do not upload it anywhere, not even to a private chat.

If you shared one by mistake, choose **Replace code** in the Stripes window at once. Phones paired before stop working,
and you pair yours again. Pictures of your screen cannot be taken back that way.

## Find out which part upsets the graphics driver

Stripes can test one part of its work at a time, gently and for about 10 seconds. Each test ends by itself and never
starts the next one.

Before you begin, close Stripes and save your work in other programs. Then run **one** command, wait for its result,
and look at the screen for a minute before you run the next. You do not have to restart in between as long as
everything is fine.

1. The processor only, without the graphics chip:

   ```powershell
   C:\apps\pc-remote-host.exe --diagnose software | Out-Host
   ```

2. Taking pictures of the screen. Move a window around while it runs:

   ```powershell
   C:\apps\pc-remote-host.exe --diagnose capture | Out-Host
   ```

3. Taking pictures and copying them into normal memory. Move a window around again:

   ```powershell
   C:\apps\pc-remote-host.exe --diagnose read | Out-Host
   ```

4. Changing colours on the graphics chip:

   ```powershell
   C:\apps\pc-remote-host.exe --diagnose convert | Out-Host
   ```

5. Compressing video on the graphics chip:

   ```powershell
   C:\apps\pc-remote-host.exe --diagnose encode | Out-Host
   ```

**Stop at the first problem.** Do not run that test again, and do not go on to the next one.

| What you see | What to do |
|---|---|
| `This part works.` and a steady screen | Go on with the next test |
| `STOP TESTING AND RESTART THE PC` | Do that. The test before the restart is the one to report |
| The screen flickers or goes black, whatever the test says | Restart the PC and write down which test it was |
| `This part failed.` | Stop. Report the test and its result |
| `Windows did not let us at the screen` | Nothing is broken. Unlock the PC, close any administrator prompt and run it again |
| `unknown option --diagnose` | The installed Stripes is too old for this |

The results are in the log as well. If all five work, the driver may still fail under more load, or when the parts run
together, so keep using `--software` if the screen has flickered before.

## For developers: reading a crash dump

Only on the PC the dump comes from, for the reason above.

A dump can only be read with the PDB of exactly the build that crashed. `scripts/release_host.ps1` saves it with the exe
in `symbols\VERSION-COMMIT-ID` in the project folder. The first lines of the log name the commit and the PDB, and `ID`
is the first eight characters of that PDB number.

Open the dump in WinDbg and enter, with your own folder in the second line:

```text
.symfix
.sympath+ C:\path\to\project\symbols\VERSION-COMMIT-ID
.reload
.ecxr
kn 60
~*kn
!analyze -v
dt ntdll!_PEB_LDR_DATA ShutdownInProgress @@c++(@$peb->Ldr)
```

| Command | Shows |
|---|---|
| `.symfix`, `.sympath+`, `.reload` | Nothing; they get Windows' symbols from Microsoft and ours from the folder |
| `.ecxr`, then `kn 60` | The place of the crash, and how the program got there |
| `~*kn` | What every other thread was doing. Look for threads inside the graphics driver (names such as `igd...`) |
| `!analyze -v` | The debugger's own summary. It names the module that crashed, which is not always the one to blame |
| `dt ntdll!_PEB_LDR_DATA ...` | `ShutdownInProgress : 0x1` means that the program was already ending |
