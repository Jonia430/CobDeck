# Third-party notices

CobDeck is MIT-licensed (see `LICENSE`). Its binary links the following
Apache-2.0 components; their license texts ship with each crate in the Cargo
registry and are reproduced by the packaging step.

- **gpui-fast / gpui-fast-platform** — Longbridge fork of Zed's GPUI
  (https://github.com/longbridge/gpui-fast), Apache-2.0. The terminal renderer,
  the Windows backend and the application entry point are built on it.
- **gpui-base** — Longbridge GPUI Kit foundations
  (https://github.com/longbridge/gpui-kit), Apache-2.0. Used for the Markdown
  preview's `TextView` (KIT-1).
- **gpui-pre** — Zed's GPUI snapshot (https://github.com/zed-industries/zed),
  Apache-2.0. Compiled and linked as a dependency of `gpui-base`; unused at
  runtime, but it supplies the application manifest resource.

Two GPUI engines are linked (see `docs/GPUI-KIT.md` §二). No source from these
projects is copied into this repository.
