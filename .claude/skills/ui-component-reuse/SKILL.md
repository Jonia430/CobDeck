---
name: ui-component-reuse
description: Enforces the project's UI component-reuse rules for ANY UI work in this repository. Use this skill whenever you create, edit, restyle, refactor, or review a UI component — buttons, rows, menus, dialogs, panels, forms, tabs, cards, overlays, or shared UI primitives — even when the user never says "reuse", "tokens", "composition", or "inheritance". It keeps styles unified through design tokens/the theme system, structure unified through composition (wrapper components + slots), and behavior unified through mixins/traits/higher-order components, while limiting inheritance to stable is-a contracts (depth ≤ 2, no concrete styles or mutable state in the base) and forbidding inheritance chains built only to make bulk edits convenient. Reach for it proactively on any component-level change so the UI stays one system instead of drifting into per-feature copies.
---

# UI Component Reuse Rules

These rules are **always on during UI development**. Treat them as a standing
lens, not a one-off checklist: before you write or change any component, decide
which of the four axes below the change belongs to; after the change, re-check
the red flags. They exist because a UI that is "unified" by copying, or by an
inheritance chain, looks fine today and rots the first time someone adds a
variant — every copy drifts, every chain level must be understood to touch the
leaf. The mechanisms below are the ones that survive change.

## The rule in one line

| Concern   | Share it through                                      |
|-----------|-------------------------------------------------------|
| Styles    | Design tokens / the theme system                      |
| Structure | Composition — wrapper component + slots               |
| Behavior  | A mixin, a trait/interface, or a higher-order component |
| Inheritance | Only for a stable **is-a** contract; depth ≤ 2; base has no concrete styles or mutable state |

Never grow an inheritance chain just to make bulk edits convenient.

## 1. Styles come from design tokens / the theme system

A component must not own a color, size, spacing, radius, shadow or font value.
It reads a named token (or theme entry) and resolves it at paint time. If the
value you need does not exist, add it to the token/theme layer first, then use
it — that single edit point is exactly what makes "change it everywhere"
possible without inheritance.

Why: tokens are the only place a visual decision lives, so a theme change,
a dark/light switch, or a brand tweak reaches every component at once. A literal
inside a component silently opts it out.

Red flags:
- `#RRGGBB`, `rgb()`, raw `px`/`rem` spacing, `font-size`, `border-radius`
  written in a component or in a base class.
- A resolved color cached in a model or used as a cache key instead of a token
  reference.
- "I'll just hardcode this one for now."

## 2. Structure comes from composition: a wrapper + slots

Build variants and layouts by **wrapping** a small primitive and passing content
through **slots** (named children, render props, content callbacks). The wrapper
owns arrangement and behavior; the slots own the content. Prefer a handful of
small composable pieces over one big component whose boolean/enum props each
switch to a different structure.

Why: composition keeps each piece independently readable and testable, and a new
variant is a new wrapper, not another branch inside a god-component. A structural
`isCompact`/`variant === "x"` flag is a signal that two components are hiding
inside one.

Red flags:
- A prop or enum that changes the component's *structure*, not just its data.
- Two near-identical components copy-pasted with a tweak; the fix is one
  primitive plus a wrapper, not a third copy.
- A "flexible" component accumulating flags until every caller passes a
  different subset.

## 3. Behavior comes from a mixin, trait, or higher-order component

Any behavior shared by more than one component — hover/selection/pressed,
keyboard navigation, focus handling, drag, disclosure, loading — lives in **one**
reusable unit: a mixin, a trait/interface with a default implementation, or a
higher-order wrapper that injects the behavior. Call sites opt in; they do not
re-implement the state machine.

Why: behavior is the most bug-prone thing to duplicate. If two lists each own
their own arrow-key/Enter handling, they will disagree within a month. One
implementation gives every consumer the same semantics for free.

Red flags:
- The same hover/selected/pressed styling logic, or the same key handling,
  written in two feature modules.
- A feature module writing its own interaction states instead of opting into
  the shared behavior unit.
- A "shared" helper that is actually copied per component because it was easier
  than extracting it.

## 4. Inheritance: only a stable is-a contract

Inheritance expresses **"is a kind of"** — a stable contract that will not churn
— and nothing else. It is not a code-sharing mechanism.

- **Depth ≤ 2** (the base plus one level). If you need a third level, the model
  is wrong: what you actually have is variants or optional behavior — compose
  them instead.
- **The base holds the contract only**: abstract members, slots, required shape.
  It must contain **no concrete styles** (those are tokens, rule 1) and **no
  mutable state** (that belongs to the instance or the composed component).
- A base that reaches for appearance or state has stopped being a contract and
  become a dumping ground.

Red flags:
- `BaseButton → PrimaryButton → IconPrimaryButton`, or any third level.
- A base class/type with default colors, padding, or a `state`/`selected` field.
- Inheritance chosen because "the implementations share some lines" rather than
  because there is a real, stable subtype relationship.

## 5. Never build an inheritance chain "to make bulk edits easy"

If the motivation is "so I can change all of them in one place", inheritance is
the wrong tool. The right answers are:

- the value is visual → a **token** (rule 1);
- the shape is shared → a **wrapper + slots** (rule 2);
- the behavior is shared → a **mixin/trait/HOC** (rule 3).

A superclass added for centralized editing becomes a chain the moment a second
variant appears, and every future change now has to reason about every level.

## Decision guide (ask in this order)

1. Is it a style value? → token / theme.
2. Is it structure or a variant? → composition (wrapper + slots).
3. Is it shared behavior? → mixin / trait / HOC.
4. Is it a genuine, stable **is-a** with a shared contract? → inheritance,
   depth ≤ 2, contract-only base.
5. Otherwise → compose.

## Worked example (framework-agnostic)

Wanted: "change every card in one place."

Bad shape — an inheritance chain built for centralized editing:

```
BaseCard        // default padding, colors, hover state, selected field
  └─ ClickableCard
       └─ SelectableCard
```

Good shape:

- padding, colors, radius → **tokens**;
- hover / selected / keyboard behavior → **one behavior unit** (mixin/trait/HOC);
- layout of header/body/footer → **Card wrapper + slots**;
- no inheritance chain at all.

The one-place edit now lives where it belongs: the token layer and the single
behavior unit.

## Review checklist

Before finishing any component work, confirm:

- [ ] No color/size/spacing/radius/font literals in components — tokens only.
- [ ] Variants are wrapper + slots, not structural flags or copy-paste.
- [ ] Shared behavior lives in one unit; feature modules opt in.
- [ ] Any inheritance is a stable is-a contract, depth ≤ 2.
- [ ] Base types contain no concrete styles and no mutable state.
- [ ] No inheritance chain whose only purpose is convenient bulk editing.
- [ ] A missing token was added to the theme, not worked around.

## When you find a violation

Fix it at the shared layer, not by forking a per-feature copy: add the missing
token, extract the duplicated behavior once, or replace the structural flag with
a wrapper + slot. Fixing it in the base is the whole point — a copy fixes one
call site and guarantees the next one drifts.

## Where the stack has no class inheritance

Some stacks have no class inheritance at all. There, read "inheritance" as the
trait/interface hierarchy and "base class" as the base trait/interface: the same
rules apply — depth ≤ 2, contract-only, no concrete styles or mutable state, no
hierarchy built for bulk edits.
