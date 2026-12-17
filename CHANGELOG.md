# Changes

What changed in each release, for the people who use BadTerm. The newest is
first. Each release's section is also its release notes.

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
