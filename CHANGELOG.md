# Changes

What changed in each release, for the people who use BadTerm. The newest is
first. Each release's section is also its release notes.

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
