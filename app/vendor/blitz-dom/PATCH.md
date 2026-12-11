# vid's patch to blitz-dom v0.3.0-beta.4

blitz-dom at the git tag `v0.3.0-beta.4` (commit `92b11f1`), MIT OR Apache-2.0,
vendored unchanged in its own commit. The only other change in that commit is
`Cargo.toml`: blitz's workspace-inherited settings written out, with blitz's
own crates pointed at the same git tag so nothing is duplicated. Every code
change is marked `vid patch`.

## The fix: hit-testing a node that was just removed

`Node::hit_inner` walks two caches, the stacking context's hoisted children
and `paint_children`, which layout refreshes. Between a DOM change and the
next layout they can still name a removed node, and the walk unwrapped each
id (`Node::with` is `get(id).unwrap()`; `hoisted_child_position` indexes the
tree). A pointer event in that window panicked the UI thread:

- `node.rs:1472` (hoisted): picking a device in a menu removed its z-indexed
  layer and panel.
- `node.rs:1483` (`paint_children`): a tile appearing as someone joined, and
  Leave clearing every tile (seen in a real call).

- `layout/paint_tree.rs` `hoisted_content_bbox`: the helper both walks
  call, indexing the same hoisted children (`tree[child.node_id]`). A peer
  leaving while sharing removed their two tiles; the next pointer move
  panicked here (2026-11-10, screen share live check).

All three now skip an id the tree no longer has. A node that is gone cannot be hit,
and the next layout refreshes the caches. vid's own workaround for the menu
(kept mounted, hidden) stays; it is harmless.

## A scrolled container took clicks meant for what is above it

`Node::hit_inner` adds the scroll offset to the point and then tests it
against zero, so a container scrolled down by `n` pixels also matched points
up to `n` pixels above its own box, and handed them to the rows scrolled out
there. Seen in the transcript panel: once the pane had scrolled, a click on
Pause in the header above it marked a line instead, until the pane was
scrolled back to its top. A scrolled container now refuses a point outside
its own box, unless a hoisted (z-indexed) child claims it. Not checked
against upstream `main`.

## Upstream has the same fix, unreleased

blitz `main` commit `f102663` (PR #1244, 2026-10-23, "Skip nodes dropped
since the last resolve during hit testing") changes the same three places
the same way. It is after `v0.3.0-beta.4` (2026-10-16), the newest
`blitz-dom` on crates.io as of 2026-11-10, and every `dioxus-native`
release pins beta.4 or older. Drop this vendoring and the `[patch]` in
`app/Cargo.toml` once dioxus-native takes a blitz-dom released after that
commit.

## Scrollbar thumbs stay visible

`BaseDocument::scrollbar_opacity` returns 1.0 whenever the `scrollbars`
feature is on. Upstream's overlay thumbs appear only once a container has been
scrolled and fade out a moment later (Chromium's overlay timings), which
leaves a list that has never been scrolled looking complete: the list of
recent rooms cut off at its fourth row with nothing to say there were more.
Painting is unchanged, so a thumb is still drawn only where content overflows.

Not a bug upstream, so there is nothing to wait for; drop this if blitz grows a
way to ask for persistent scrollbars (`scrollbar-gutter`, or an option).

