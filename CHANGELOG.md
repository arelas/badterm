# Changes

What changed in each release, for the people who use BadTerm. The newest is
first. Each release's section is also its release notes.

## 1.2.10

- **An update says what it is doing, and never stands still.** While it
  installs, the dialing directory's line names each step and counts the
  seconds: "Installing BadTerm 1.2.10: checking its signature, 14 s". On a
  Mac an update could sit on "Installing" until the directory was closed
  and opened again.
- Each program an update runs (on a Mac: hdiutil, codesign and ditto) has
  two minutes, or ten when it asks for a password. One that runs over is
  stopped, the line says which, and `U` tries again. One that leaves a
  helper running no longer holds the update up.
- A Mac no longer slows an update down while BadTerm is behind other
  windows (App Nap): the update is work you asked for.
- After 20 minutes the line says the update is stuck: quit BadTerm and open
  it again, and it offers the update again. Each step goes into BadTerm's
  log with its time.
- **This update itself is still installed by the version you have.** On a
  Mac, keep BadTerm's window in front until the line says "U restarts now",
  then press `U`. If it stays on "Installing" for several minutes, quit
  BadTerm (Cmd-Q) and open it again, or download BadTerm from badterm.com.

## 1.2.9

- **Quick dial: Ctrl-I calls any address at once.** On the start screen or in
  the middle of a call, press `Ctrl-I`, type an address and press `Enter`: no
  entry in the dialing directory is needed. `Esc` goes back to where you were.
  It takes what the directory's `Q` (Quick connect) took, and that is the same
  box now: a host, `host:port`, `ssh://guest@bbs.example.org`. The `Tab` key
  still sends a Tab, and a game that asks for held keys keeps its `Ctrl-I`,
  as an Atari BBS does.
- A mistyped address stays in the box to be put right. It was thrown away.
- An address the directory has is called with that entry's settings and
  login. One that names another account (`ssh://guest@...`), or has a password
  in it, is called with those: from a link or the command line, the entry's
  were used instead.
- An entry half filled in is still there after a call was made or ended over
  it. "Call in a new tab, or hang up?" takes Alt-N for the new tab, and No
  goes back to the call.

## 1.2.8

(There is no 1.2.7: it was not released.)

- **Pictures come ready to draw.** 1.2.6 took the sounds out of the way of
  the picture; this takes out the work on the pictures a BBS sends. One it
  draws from what BadTerm keeps was still worked out between two frames, and
  again each time it was drawn. Now that is done once, beside the window,
  and the picture is kept ready in memory. One of 640 x 400 held the window
  for 8 ms, and one sent as it is drawn for 11 to 16; now both 1 to 3 ms
  (measured on Linux). What a BBS sends after a picture waits until it is
  drawn, so text written over a picture is over it, as before.
- **So do RIP's.** Icons, scenes, fonts, and the variables BadTerm saves for
  a BBS are read and written beside the window, and the icons a screen has
  yet to draw are read meanwhile. Ten icons held the window for 1.9 ms; now
  for about 1, and a slow disk does not hold it at all.
- What had to wait for a picture is shown a few milliseconds at a time, so
  the window goes on drawing however much came meanwhile.
- **A disk that stands still is waited for once.** Calling a BBS again while
  the last call's files could not be written (a network drive that went
  away, say) waited five seconds at each thing the BBS asked about them.
  What such a BBS goes on asking no longer piles up without end, either.
- One damaged sound or picture could cost the rest of the call its sounds
  and pictures. Now only that one is missing.
- A picture a BBS draws again and again though it never sent it is looked
  for once, not at every draw, so the text around it comes without a wait.
- With two windows on the same BBS, a picture one of them was sent anew could
  still be drawn as it was before in the other. And on Windows and the Mac,
  of two pictures whose names differ only in upper and lower case, the first
  could be drawn where the last was meant.
- A sound that had to be left out because the disk was too far behind is
  silent. The one before it in the same place played again.
- On Windows, a file that a virus scanner is just looking at gets its name a
  moment later, instead of being given up and sent again by the BBS; and a
  name such as `COM1 .wav`, which Windows takes for a serial port, is
  refused, as `COM1.wav` was.
- ANSI art opened from a file shows whole: after a JPEG XL picture, or a
  tune of the kind the screen waits for, the rest of it was missing.

## 1.2.6

- **A sound never costs the picture a frame.** Looking through what BadTerm
  keeps for a BBS, writing each file it sends, reading a sound to play it:
  all of it was done between two frames. Now it is done beside the window,
  which only passes on what came. On a Mac, during the Vortex's logon animation: a BBS
  asking which of 2,185 sounds are kept, with BadTerm's notes of them gone,
  held the window for 134 to 138 ms, and a three-minute WAV file for 97 to
  100 ms; both now 0.2 ms at the most. The 195 sounds of a real call held it
  for up to 3.7 ms at a time; now 0.3, with as many frames a second as when
  no sound comes. Windows and Linux do it the same way.
- What a BBS sends is in memory at once and goes to the disk when there is
  time, so a sound just sent plays without waiting for the disk. What a BBS
  asks is answered in the order it asked. The files are whole on the disk
  soon after they come, also when the call ends then. Closing BadTerm waits
  up to two seconds for them; any that are not on the disk by then are
  missing, never half there, and the BBS sends them again.
- A large file sent in pieces that is given up leaves nothing on the disk.
- RIP's sound effects are made beside the window too (the alarm held it for
  a few milliseconds).

## 1.2.5

- **Smooth while a BBS sends its sounds.** Each sound that finished arriving
  had BadTerm look at every file it keeps for that BBS, and write its two
  lists of them again, before it drew the next frame. On a Mac with 2,185
  sounds kept and 195 more arriving within 14 seconds, as the Vortex sent
  them in a real call, that held the window for up to 30 ms at a time, and
  an animation fell from 104 to 86 frames a second with gaps of up to 55 ms
  between frames. BadTerm now reads what it keeps once a call and counts
  along, and saves its lists beside the window: 3 ms at the worst,
  102 frames a second, and gaps as with no sound arriving. It was so on
  every system, and worse the more sounds were kept.
- `BADTERM_TRACE=<file>` writes when packets came in and frames were drawn:
  times only, nothing of what was said or typed.

## 1.2.4

- **On a Mac the status bar says Hang up is `Shift-Cmd-H`, whole.** It said
  `Cmd: D Dir Shift-H Hangup`, which reads as Cmd-H, and Cmd-H hides BadTerm,
  as it hides any Mac program. Every key in the bar that needs Shift is now
  said as it is pressed, after a call as well as on one. Where the bar is too
  narrow for all its keys, Upload is left out first and the rest stay.

## 1.2.3

- **A Mac draws its window on the GPU, as BadTerm's web version does.**
  1.2.2 still scaled every frame to the window's full Retina size on the
  CPU (7 million pixels in a maximized window) and copied it to macOS, up to
  the monitor's 120 times a second while a BBS animates. Measured on an M3
  Pro with the Vortex's front door in a maximized window: 63% of a core at
  95 frames a second, and in phosphor mode 77 to 93% at only 59. Now the
  frame goes to the GPU at its own size (640 x 416 pixels for 80 x 25), only
  the rows that changed, and the GPU makes the window's picture from it:
  31 to 32% of a core at the board's full 115 frames a second, phosphor mode
  included, whatever the window's size; 17% at 60 frames a second, the rate
  Safari draws the web version at; 2% with the screen still. The picture is
  the same to the bit, its sharp scaling, bezels and phosphor mode with it:
  a test draws it both ways and compares every pixel. `BADTERM_GPU=0` draws
  on the CPU as before. Linux and Windows are unchanged.
- `BADTERM_STATS=1` also logs the GPU's own time for each frame, and keeps
  a measured Mac out of App Nap. `BADTERM_GPU_CHECK=1` draws every frame
  both ways and logs how many pixels differ.

## 1.2.2

- **Much faster on a Mac.** Measured on an M3 Pro with its Retina XDR
  display: BadTerm took 20 to 40 ms to hand each frame to macOS, which
  converted every pixel to the display's colors on the CPU, so animations
  such as a BBS's front door fell to 8 to 16 frames a second while BadTerm
  used a third of a core or more. It now hands macOS two GPU-shared surfaces
  in turn, tagged sRGB, writing only the rows that changed: about 2 ms a
  frame, the colors matched on the GPU, and a fraction of the CPU. Linux and
  Windows are unchanged.
- `BADTERM_STATS=1` makes BadTerm log, once a second, how many frames it
  drew and what drawing and showing them cost.
- BadTerm tells a BBS that it takes sounds in pieces (SyncTERM's `C;Append`)
  with feature number 9001 instead of 102, which CTerm gives to MIDI, so a
  BBS asking both questions is never told BadTerm plays MIDI. The Vortex
  takes both numbers.

## 1.2.1

- The start screen offers the four things to begin with: the dialing
  directory, settings, help and exit. The ANSI art viewer (Alt-F) is on the
  help screen with BadTerm's other keys, and works as before.

## 1.2.0

The second and last round of the grand review: every fix of 1.1 used again
in a real window, what the first round could not reach, and whole journeys a
person takes, from a SyncTERM user moving over to a first evening on a BBS.
What it found, fixed, each with a test that fails without the fix:

### Calls and file transfers

- Two tabs downloading files of the same name at once both keep theirs; the
  second is saved as "name (1).ext".
- A file that cannot be saved (a folder that cannot be written, a name too
  long) is skipped and the rest of a ZMODEM batch still arrives, with the BBS
  back at its prompt; an upload file that cannot be read is skipped and the
  others go.
- Files whose names are not UTF-8 (old Latin-1 archives) can be uploaded
  under their real names, and very long download names keep their
  extension.
- A very fast connection (a board on your LAN, a shell printing a huge file)
  no longer fills memory: BadTerm reads only as far ahead as it shows, stays
  near 35 MB, and Ctrl-C acts at once. With a modem speed emulated, the BBS
  is slowed to it, as with a real modem.
- Transfer errors give the reason first and the file's name, not its path,
  and a 40-column status bar keeps "Esc cancels" during a transfer.

### The screen and art

- Art opened in the viewer (Alt-F, `badterm FILE`) or drawn with `--render`
  shows as 16colo.rs and a BBS show it: old art no longer loses lines or rows
  of its logo, and pieces pulled up a row sit where the artist put them.
  Files whose writer put a line break after every full 80-column row show an
  empty row after each, as everywhere else.
- A board can set the speed its text arrives at, as in SyncTERM: an
  animation marked for 2400 bps plays at that speed, and the status bar says
  so.
- A drag selection scrolls: hold the mouse above or below the text, or turn
  the wheel while dragging, and copy a listing longer than the window in one
  go.
- `--render` takes its options anywhere on the command line, and a missing
  output file is said, not written as an option's name.

### Pictures and sound

- A door's sound is not lost when the sound cache is full.
- A goodbye tune a BBS plays as it hangs up is heard to the end, with its
  screen, before the call is over (Alt-H still cuts it off).
- A switch pressed several times (Alt-M, Alt-P, Alt-A) names the setting it
  is on now, at once.
- A sixel picture that claims to be far taller than what it draws no longer
  scrolls the screen away.
- RIP: in a text window that does not start at the left edge, long lines go
  on at the window's edge; radio buttons and check boxes show what is chosen.
- On Linux a bell set to "The system's" (from a Windows or Mac file) beeps.

### Keys and the desktop

- A damaged directory or settings file no longer writes its offending line
  (which can be a password) into badterm.log or "Copy a report": the log
  says the line's number and what is wrong, and only you can read it.
- A Viewdata call starts with no cursor, as on a Prestel set and in
  SyncTERM, so the arrows send Prestel's codes; a host that switches the
  backspace mode (`CSI ? 67 l`) gets DEL from Backspace.
- The status bar answers the key just pressed: a key pressed again says its
  notice once, and a notice about something over is taken back.
- The help screen names Alt-N and Alt-T on lines of their own, and Settings
  shows each folder's own name with "(default)" after it.
- Save as a theme refuses a built-in scheme's name, a theme that cannot be
  imported says which line is wrong, and hotkeys given one key by hand keep
  a key each.

### The dialing directory

- Pressing I finds SyncTERM's own list at the top of the picker, already
  chosen. Ctrl-H shows or hides hidden folders in every file picker.
- Exporting to a SyncTERM list and importing it back no longer adds copies.
- After a quick connect, Y to "Keep this BBS?" opens the new entry's form, as
  SyncTERM does, so its name and login can be filled in while remembered.
- A script started with Alt-J at a Login: prompt answers it at once.
- A change that could not be saved (a full disk, a folder that cannot be
  written) is tried again until it is saved, and the exit question says if
  it still is not.
- A capture is complete on disk as soon as the board hangs up.
- With two calls open, a notice from the other call names its tab.
- Downloads go to ~/Downloads/BadTerm on a Linux system that names no
  downloads folder, as the README always said.
- `--import` and `--export` say when they find a damaged directory, and
  where the original is kept.
- A SyncTERM list date in the hour the clocks go back is read as SyncTERM
  reads it; Ctrl-U clears the Port field; import messages count right and
  say which entries were kept as they are.
- BadTerm killed in the middle of a save leaves no temporary file behind.

### Changes you may notice

- Y to "Keep this BBS?" opens the entry's form (Esc keeps it as added).
- The README lists the keys that differ from SyncTERM's (Alt-D is the
  directory; download is Alt-G).

## 1.1.0

The first of two rounds of a grand review of 1.0: every feature used as a
person uses it, in a real window, against servers of the kinds BBSes run,
and set beside what SyncTERM does. What it found, fixed, each with a test that
fails without the fix:

### Calls and file transfers

- Big uploads work again: a ZMODEM upload of a few megabytes finishes in
  seconds, as in 0.4.18. In 1.0.0 one over about 256 KB stalled, and the
  rest of the file spilled onto the BBS's menu. YMODEM-G uploads, SSH and
  modem calls too.
- An SSH entry with an SSH login of its own logs in to SSH with that name,
  and keeps its user name and password for the BBS's own login.
- Alt-U with ZMODEM types `rz` and Enter first, as sz does, and gives up
  after ten tries at a prompt that only echoes, instead of sending forever.
- An XMODEM or YMODEM upload started after the BBS's receiver begins at
  once, instead of about ten seconds later.
- A modem call stays up when the board's first screen says "NO CARRIER".
- Kermit files keep the names they have on the BBS (small.txt, not
  SMALL.TXT).
- Notices on the status bar take turns and are read whole: a new SSH key's
  fingerprint, an old board's encryption.
- The transfer windows show their figures and keys on a 40-column screen,
  and a long fingerprint or path is shown whole in a box.
- RLogin tells the board the entry's baud rate.

### The screen

- A board that changes fonts no longer redraws what is already on the
  screen: a line written in CP866 stays Cyrillic after the board switches
  back to CP437, and copied text comes out in each line's own font.
- A tab with no tab stop left on the line goes to the start of the next
  line, and `ESC 8` restores only where the cursor was, not its colors, as
  in SyncTERM.
- Underlines are drawn for Unix hosts (UTF-8) only. SyncTERM draws none on
  a BBS, as a VGA in color had none.
- Blinking text and the cursor blink at SyncTERM's and the VGA's rate,
  twice as fast as before.
- A chat or reader that keeps a title at the top fills the scrollback, and
  the scrollback holds still while the board sends more.
- Links a board makes (OSC 8) have a dotted line under them, as in
  SyncTERM, and a double-clicked web address that wraps onto the next row
  is copied whole.
- The ANSI viewer starts long files at their first line.
- Screenshots (Alt-S) and `--render` pictures are compressed: tens of
  kilobytes, not most of a megabyte.
- On 40-column screens the status bar fits its message, and keeps Help and
  Hang up.
- Avatar colors with their top bit set no longer blink, and on UTF-8 boards
  an accent sent after its letter combines with it.
- A scrolling region past the bottom of the screen is ignored, and the
  origin-mode and color queries are answered as SyncTERM answers them.

### Pictures and sound

- IGS boards' login prompts show whole.
- ANSI music written with note numbers is in tune (N33 is 440 Hz), and a
  doubled dot lasts as SyncTERM has it.
- A stereo VOC sound plays at its own pitch and length.
- RIP: buttons show pressed while held and send when let go; `$X$` and
  `$Y$` follow the mouse; the six RIP sounds are six different sounds, as in
  SyncTERM; labels stay inside their buttons without Borland's fonts, and
  fonts added during a call are used from the next screen; the question box
  says "Enter answer".

### Keys and the desktop

- A letter typed in an empty dialing directory no longer closes BadTerm.
- F1 to F4 send what SyncTERM sends (`ESC [ 11 ~` to `ESC [ 14 ~`).
- Doors that turn on DoorWay mode get the PC's scan codes.
- Viewdata, BBC Mode 7, C64 and Atari ST boards get the keys SyncTERM
  sends them.
- The window keeps its size when the directory, help or settings opens over
  a 40- or 132-column call.
- The fire behind the directory stands still while BadTerm is in the
  background.
- An AppImage that updates itself no longer leaves the old one mounted
  (from the next update on).
- `badterm host 2 3` is refused instead of calling port 3.

### The dialing directory

- Somebody else's list can no longer turn on SSH agent keys.
- With two windows open, saving an entry's form saves only what was changed
  there.
- On RLogin and SSH boards, Alt-L sends the system password at once.
- Music Off survives an export to SyncTERM's list and back.
- An entry made by a newer BadTerm is not dialed as telnet.
- A 0.4 window still open no longer loses what 1.x added.
- A damaged file's message shows the whole name it was kept under, and a
  file with letters that are not UTF-8 is kept before it is rewritten.
- With `--config` or a portable copy, the log is kept in that folder too.
- Boards from icy_term's phonebook arrive in a group of their own.

### Changes you may notice

- Underlines show only on Unix hosts, and blinking is twice as fast.
- RIP's sounds are silent when sound is off (Alt-M), like every other sound
  a BBS makes.
- A settings file from 0.4.17 or earlier has the update check turned on,
  once, as 1.0 did.
- With a 0.4 window open beside a 1.x one, an entry deleted in the old
  window comes back; delete it again.
- Each character cell keeps its own font: about 3 MB more for a full
  scrollback.

## 1.0.0

The first BadTerm that is not a test release. Every feature was checked
against what SyncTERM, the other BBS terminals and the desktop's own programs
do, and was made to do the same wherever the community has a standard.

### Calls

- Telnet asks for what it needs first (binary, echo, the terminal type),
  as SyncTERM does, and honours binary both ways. A board that gets binary
  wrong can be told not to use it (`Telnet binary` in its entry).
- The terminal type a BBS is told is the emulation's own name for PETSCII,
  ATASCII, Viewdata, Mode 7 and IGS, so a board that switches on it switches.
- SSH reaches old boards: their older key exchanges and ciphers are offered
  after the modern ones. It asks for a user name when the entry has none,
  offers only the entry's key file unless the entry says `SSH agent keys`,
  and says so plainly when a board's host key has changed.
- An SSH board whose SSH login differs from its BBS login has an `SSH login`
  of its own; RLogin's two names can be swapped for boards that want them
  the other way round.
- IPv6 falls back to IPv4 at once when a board doesn't answer on it, and a
  quiet call is kept alive.
- A call that fails says why, in a box, with what you can do about it.
- Modems: writing to the modem never freezes the window, a dial can be
  stopped, and `NO CARRIER` is taken as the end of a call only when the
  modem says it alone.

### File transfers

- ZMODEM downloads take 8K blocks, a file the BBS skips is reported as
  skipped, and a cancel from the BBS ends the transfer cleanly.
- Uploads never freeze the window.
- A download is resumed only into the same file from the same BBS; anything
  else starts over.
- Ctrl-X and Ctrl-C cancel a transfer, as on a BBS's own prompts.
- Kermit can no longer crash BadTerm.

### The screen

- Text wraps at column 80 as SyncTERM and ANSI.SYS wrap it, so a board's
  art lines up. Unix hosts (an `xterm` terminal type), RIPscrip and a board
  imported from SyncTERM with `ForceLCF` keep the held wrap they expect.
- ANSI art in the viewer is read as art viewers read it, with the letter
  spacing, font and shape its SAUCE record names. XBin and BIN files open
  too.
- Tab stops a BBS sets, the cursor moves and mode saves CTerm 1.332
  promises, the color queries, and SyncTERM's version query are answered.
- Avatar can no longer hang BadTerm with nested repeats.
- A BBS can make text a link (OSC 8); a click opens it.
- A C64 or Atari cursor is a block, as on those machines.

### Pictures

- RIPscrip scenes are drawn as RIPterm drew them: circles, arcs, pies,
  fills, Bezier curves and stroked fonts (Borland's `.CHR` fonts, from the
  fonts folder). Buttons have their own styles and their hot keys work.
- Sixel doors keep their colors between pictures and fill the screen's
  width.
- JPEG XL pictures decode beside the window, so text keeps coming, and a
  picture too big to be real is refused.
- Pictures in the scrollback take bounded memory, so a long call with many
  pictures stays quick.
- A piece of the screen copied with SyncTERM's pixel copy keeps its text.
- Nothing a BBS sends as a picture can close or freeze BadTerm.

### Keys, the mouse and the clipboard

- On Wayland the clipboard works as in other programs. On X11 a copy
  stays on the clipboard for as long as BadTerm is open. The middle button pastes the
  selection and the right button pastes the clipboard. Ctrl-Shift-C and
  Ctrl-Shift-V copy and paste.
- On a Mac, Option types accents and dead keys as in other programs. Cmd-Q
  asks before it hangs up a call. Cmd-C, Cmd-H, Cmd-M and Cmd-W do what they
  do everywhere on a Mac, so BadTerm's own Capture, Hang up, Sound and
  8/9-dot are Shift-Cmd-C, -H, -M and -W there.
- Text typed through an input method arrives, and Alt with digits on the
  keypad types a character even when Num Lock changes in between.
- A key held as the window comes up types nothing until it is let go.
- Settings has a sixth tab, Keys, with the macros and BadTerm's hotkeys.
- Pasted quotes and dashes arrive as the plain characters a BBS expects.

### The dialing directory and settings

- Two BadTerm windows can be open at once without losing each other's
  entries or settings: each save merges what the other changed.
- A settings file or directory that can't be read is kept beside it under
  another name, never written over, and a newer BadTerm's settings are left
  alone by an older one.
- Imports bring in SyncTERM's whole list, and give a list from somewhere
  else no say over where files go or what runs, unless you say the list is
  your own. An import can be undone with `U`.
- Exports leave passwords out unless asked (`--with-passwords`).
- After a quick connect BadTerm offers to keep the board.
- A system password per board, sent third by Alt-L.
- `--config DIR`, or a file named `portable` beside the program, keeps
  everything in one folder.

### Everywhere

- BadTerm writes a log (`badterm.log`), and a crash leaves a report in it.
  `Copy a report` in Settings puts what a bug report needs on the clipboard.
- The first window is bigger on high-DPI screens, and the visual bell's
  flash is softer.
- A capture is written in the BBS's own character set.

### Changes you may notice

- The right mouse button pastes. Turn it off in Settings, General.
- On a Mac, four of BadTerm's hotkeys moved to Shift-Cmd (above).
- SSH no longer offers the agent's keys or `~/.ssh` unless the board's entry
  has `SSH agent keys` on.
- A partial download left by 0.4 starts over instead of resuming.

### Not yet

- RIPterm's own icons and 8x8 font, and Borland's fonts shipped with
  BadTerm: some RIP scenes need the fonts in the fonts folder.
- The RIP text window's right edge and its smaller sizes.
- A signed update for Linux, Intel Macs and Linux on ARM.

## 0.4.18

- Drawing costs a fifth of what it did: no more often than the monitor
  shows, and only the rows that changed.
- BadTerm updates itself when asked: one quiet line in the dialing directory
  says a newer one is out, and `U` gets it.
- BadTerm's own screens are drawn in its logo's metal and fire.
- Sound as CTerm plays it: ANSI music in the right octave, remembering its
  settings, a mixer for each call, the bell apart, and a volume.
- The file cache as SyncTERM keeps it.

Earlier releases are in [ROADMAP.md](ROADMAP.md).
