# Web chat drawn like the app's (2026-12-17)

## Why

The phone page (`tern --web`) shows a Tern chat tab as a chat, but it was
hand-built HTML: it groups entries its own way and has its own look, so it
never matches the desktop's chat (T3 look: runs of tool calls folded into a
sentence, a finished turn folded behind "Worked for 12s", receipts, the
composer card). The user wants it the same, and to stay the same when the
app's templates or theme change.

## Approach (picked by the user)

1. **One timeline.** The rows a chat shows (`Row`, `Bar`, `Holder`, `Open`,
   `build`, `body_rows`, `kept`, `drawn`, `turn_files`) move from
   `tern-app/src/chat_view.rs` to `tern-chat::timeline`, with no GPUI. The
   app builds its rows through it (no behavior change); the web server
   builds the same rows for the page. App-only rows (the message queue)
   stay the app's: it appends them.
2. **The app's templates in the page.** The server sends the page the
   compiled `chat.*` templates and the element styles resolved for the
   theme in use; the page has a small interpreter that turns a template
   and a scope into DOM (element, layout, when, each, text, icon, states,
   frame/button/slot hooks). Behavior is attached in JS by frame and
   button name, as the app attaches it in Rust.
3. Composer, approval and question cards come from their templates too.

Rejected: matching the look by hand in CSS (drifts whenever the app's
templates change; against CLAUDE.md's rule that UI goes through the
template engine).

## Order

Step 1 first, as its own change with the app unchanged, verified by the
app's tests and a look at the app. Then step 2 (rows to the page, the
interpreter), then step 3.

## Left to the builder

The interpreter's coverage grows with the templates the chat uses; a node
kind it can't draw is reported in the console, never dropped silently.
