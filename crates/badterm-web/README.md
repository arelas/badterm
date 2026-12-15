# BadTerm for the web

BadTerm in a web page: one element, `<badterm-terminal>`, for a BBS's own
site. It is the desktop program's own terminal, fonts, renderer, SyncTERM
sound and music, and file transfers (`badterm-core` and parts of `badterm`),
compiled to WebAssembly. The call, the picture and the sound run in a worker,
so a busy page doesn't hold them up.

## Building

```sh
rustup target add wasm32-wasip1
crates/badterm-web/build.sh
```

That makes `dist/web/badterm-<version>/`: static files, about 1.2 MB as a
visitor downloads them if the server compresses `.wasm`. Put the folder on
the web server as it is, under its versioned name, so that browsers never mix
the files of two versions.

To try it: `node crates/badterm-web/demo/serve.mjs`, then
<http://127.0.0.1:8794/>. The page calls a stand-in board with an animation,
sound, the mouse and ZMODEM both ways.

## In a page

```html
<script type="module" src="/badterm-0.4.15/badterm.js"></script>
<badterm-terminal name="My BBS" url="wss://bbs.example.com:8811"></badterm-terminal>
```

The BBS must take calls by WebSocket (ENiGMA½ and Synchronet can; a
WebSocket-to-TCP proxy serves for others). From an https page it has to be `wss:`.

| Attribute | |
| --- | --- |
| `url` | The BBS's WebSocket address |
| `host`, `wss-port`, `ws-port` | Instead of `url`: the page's own scheme picks the port; `host` is the page's unless given |
| `name` | The BBS's name |
| `call-label` | The button's words, if not "Call" and the name |
| `splash` | An `.ans` file to show before the call |
| `autoconnect` | Call at once. Browsers allow no sound until the visitor clicks or types |
| `protocol="raw"` | The BBS's WebSocket doesn't speak telnet |
| `encoding` | `cp437` (the default), `utf8` and the others of the dialing directory |
| `cols`, `rows`, `font` | The screen, if not 80x25; CTerm's font number |
| `ice="on"`, `ice="off"` | Start with iCE colors on or off |
| `scrollback` | Lines kept (2000); `0` for none, and the wheel stays the page's |
| `music` | ANSI music: `on`, `all` (also `CSI M` and `CSI N`), or `off`, which turns off all sound |
| `volume` | 0 to 1 |
| `baud` | Show text at this speed |
| `nine-dot` | 9-pixel characters, as a VGA card's |
| `aspect="4:3"` | The picture's shape, if not its own |
| `scaling="integer"` | Only whole multiples of a pixel |
| `controls="off"` | No strip with sound, full screen and hang up |

It is as wide as its place in the page and as tall as the picture asks; give
it a `width`, `max-width` or `height` in CSS for another size. The colors are
`--badterm-accent`, `--badterm-panel`, `--badterm-strip` and `--badterm-ink`.

From a script: `call()`, `hangUp()`, `send(text)`, `focus()`,
`toggleFullscreen()`, `connected`, `muted`, `splash` (bytes or base64), and
`look()`, a promise of the screen's text and how it is running. Events:
`badterm-connect`, `badterm-disconnect`, `badterm-title`, `badterm-bell`.

## What the web server has to allow

- `.wasm` sent as `application/wasm`, and the page over https: browsers give
  an http page no sound.
- With a Content-Security-Policy: `'wasm-unsafe-eval'` in the `script-src`
  **of BadTerm's own folder** (it is the workers that compile the module, and
  a worker goes by the policy its own file came with; the rest of the site
  can do without), and the BBS's address in `connect-src` there. Nothing
  inline is used.

Browsers: Chrome and Edge 99, Firefox 114 and Safari 16.4 or later should have
what it needs. It is tested in Chromium and, but for hearing it, in Firefox;
not yet in Safari or on a real phone.

## Not in it

SSH, RLogin and modems (a page can only open WebSockets), RIPscrip's
questions, the phosphor mode, scripts, and the dialing directory.

Sounds a BBS stores (CTerm's cache) are kept in the browser, apart for each
BBS, up to 64 MB. Files it sends are offered to the visitor to save; nothing
is written to their disk unasked.

## Testing

`node --test crates/badterm-web/tests/*.mjs` after `build.sh` runs the built
module in Node (ZMODEM against lrzsz, if it is installed). The module is also
a plain crate, so `cargo clippy --all-targets` on any system covers it.
