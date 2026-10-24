import { useEffect, useRef } from 'react';
import { basicSetup } from 'codemirror';
import { Compartment, EditorState, StateEffect, StateField } from '@codemirror/state';
import { Decoration, EditorView, keymap, type DecorationSet } from '@codemirror/view';
import { defaultKeymap, indentWithTab } from '@codemirror/commands';
import { searchKeymap } from '@codemirror/search';
import { indentUnit, LanguageDescription, type LanguageSupport } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { oneDark } from '@codemirror/theme-one-dark';

const setHitHighlight = StateEffect.define<{ from: number; to: number } | null>();

/**
 * Temporary highlight for a search hit. The effect is cleared after a couple
 * of seconds, so normal editing is unaffected.
 */
const hitHighlightField = StateField.define<DecorationSet>({
  create: () => Decoration.none,
  update(value, tr) {
    let next = value.map(tr.changes);
    for (const effect of tr.effects) {
      if (!effect.is(setHitHighlight)) continue;
      next = effect.value
        ? Decoration.set([
            Decoration.mark({ class: 'cm-hive-hit' }).range(effect.value.from, effect.value.to),
          ])
        : Decoration.none;
    }
    return next;
  },
  provide: (field) => EditorView.decorations.from(field),
});

const hiveTheme = EditorView.theme(
  {
    '&': {
      backgroundColor: 'transparent',
      color: '#d6dbe2',
      height: '100%',
      fontSize: '12.5px',
    },
    '.cm-scroller': {
      fontFamily: "'JetBrains Mono', 'Cascadia Mono', 'SFMono-Regular', Consolas, monospace",
      lineHeight: '1.58',
      overflow: 'auto',
    },
    '.cm-content': {
      padding: '12px 0 80px',
      caretColor: '#c8f56a',
    },
    '.cm-gutters': {
      backgroundColor: '#0a0d11',
      color: '#495365',
      border: 'none',
      paddingRight: '4px',
    },
    '.cm-activeLineGutter': {
      backgroundColor: 'rgba(200,245,106,.05)',
      color: '#9aa6b8',
    },
    '.cm-activeLine': {
      backgroundColor: 'rgba(255,255,255,.025)',
    },
    '.cm-selectionBackground, &.cm-focused .cm-selectionBackground, ::selection': {
      backgroundColor: 'rgba(200,245,106,.18) !important',
    },
    '.cm-cursor': { borderLeftColor: '#c8f56a' },
    '.cm-searchMatch': { backgroundColor: 'rgba(200,245,106,.22)', outline: '1px solid rgba(200,245,106,.45)' },
    '.cm-hive-hit': {
      backgroundColor: 'rgba(200,245,106,.32)',
      outline: '1px solid rgba(200,245,106,.6)',
      borderRadius: '2px',
    },
    '.cm-panels': { backgroundColor: '#10141a', color: '#d6dbe2' },
    '.cm-panels.cm-panels-top': { borderBottom: '1px solid #222a34' },
    '.cm-tooltip': { backgroundColor: '#141a21', border: '1px solid #2a3441' },
  },
  { dark: true },
);

function readonlyExtensions(readonly: boolean) {
  return [EditorState.readOnly.of(readonly), EditorView.editable.of(!readonly)];
}

export interface EditorRevealTarget {
  line: number;
  column: number;
  length: number;
  nonce: number;
}

export function CodeEditor({
  value,
  path,
  readonly,
  reveal,
  onChange,
  onSave,
}: {
  value: string;
  path: string;
  readonly: boolean;
  reveal?: EditorRevealTarget | null;
  onChange: (text: string) => void;
  onSave: () => void;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
  const revealTimer = useRef<ReturnType<typeof setTimeout> | null>(null);
  const onChangeRef = useRef(onChange);
  const onSaveRef = useRef(onSave);
  const readonlyCompartment = useRef(new Compartment());
  const languageCompartment = useRef(new Compartment());
  onChangeRef.current = onChange;
  onSaveRef.current = onSave;

  useEffect(() => {
    const host = hostRef.current;
    if (!host) return;
    const normalizedValue = value.replace(/\r\n/g, '\n');
    const state = EditorState.create({
      doc: normalizedValue,
      extensions: [
        basicSetup,
        oneDark,
        hiveTheme,
        hitHighlightField,
        EditorView.lineWrapping,
        indentUnit.of('  '),
        keymap.of([
          {
            key: 'Mod-s',
            preventDefault: true,
            run: () => {
              onSaveRef.current();
              return true;
            },
          },
          ...defaultKeymap,
          ...searchKeymap,
          indentWithTab,
        ]),
        readonlyCompartment.current.of(readonlyExtensions(readonly)),
        languageCompartment.current.of([]),
        EditorView.updateListener.of((update) => {
          if (update.docChanged) onChangeRef.current(update.state.doc.toString());
        }),
      ],
    });
    const view = new EditorView({ state, parent: host });
    viewRef.current = view;
    if (!readonly) requestAnimationFrame(() => view.focus());

    const description = LanguageDescription.matchFilename(languages, path);
    if (description) {
      void description
        .load()
        .then((support: LanguageSupport) => {
          if (!viewRef.current) return;
          viewRef.current.dispatch({
            effects: languageCompartment.current.reconfigure(support),
          });
        })
        .catch(() => {
          /* language package failed to load */
        });
    }

    return () => {
      if (revealTimer.current) clearTimeout(revealTimer.current);
      view.destroy();
      viewRef.current = null;
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [path]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    view.dispatch({ effects: readonlyCompartment.current.reconfigure(readonlyExtensions(readonly)) });
  }, [readonly]);

  useEffect(() => {
    const view = viewRef.current;
    if (!view) return;
    const normalizedValue = value.replace(/\r\n/g, '\n');
    const current = view.state.doc.toString();
    if (current === normalizedValue) return;
    view.dispatch({
      changes: { from: 0, to: view.state.doc.length, insert: normalizedValue },
    });
  }, [value]);

  // Jump to the line/column of a search hit (or any programmatic reveal).
  useEffect(() => {
    const view = viewRef.current;
    if (!view || !reveal) return;
    const lineNumber = Math.min(Math.max(1, reveal.line), view.state.doc.lines);
    const line = view.state.doc.line(lineNumber);
    const column = Math.min(Math.max(1, reveal.column), line.length + 1);
    const from = line.from + column - 1;
    const to = Math.min(line.to, from + Math.max(1, reveal.length || 1));
    view.dispatch({
      selection: { anchor: from, head: to },
      effects: [setHitHighlight.of({ from, to }), EditorView.scrollIntoView(from, { y: 'center' })],
    });
    view.focus();
    if (revealTimer.current) clearTimeout(revealTimer.current);
    revealTimer.current = setTimeout(() => {
      if (!viewRef.current) return;
      viewRef.current.dispatch({ effects: setHitHighlight.of(null) });
    }, 2400);
    return () => {
      if (revealTimer.current) clearTimeout(revealTimer.current);
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [reveal?.nonce, path]);

  return <div className="code-editor" ref={hostRef} />;
}
