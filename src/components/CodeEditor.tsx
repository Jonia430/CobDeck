import { useEffect, useRef } from 'react';
import { basicSetup } from 'codemirror';
import { Compartment, EditorState } from '@codemirror/state';
import { EditorView, keymap } from '@codemirror/view';
import { defaultKeymap, indentWithTab } from '@codemirror/commands';
import { searchKeymap } from '@codemirror/search';
import { indentUnit, LanguageDescription, type LanguageSupport } from '@codemirror/language';
import { languages } from '@codemirror/language-data';
import { oneDark } from '@codemirror/theme-one-dark';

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
    '.cm-panels': { backgroundColor: '#10141a', color: '#d6dbe2' },
    '.cm-panels.cm-panels-top': { borderBottom: '1px solid #222a34' },
    '.cm-tooltip': { backgroundColor: '#141a21', border: '1px solid #2a3441' },
  },
  { dark: true },
);

function readonlyExtensions(readonly: boolean) {
  return [EditorState.readOnly.of(readonly), EditorView.editable.of(!readonly)];
}

export function CodeEditor({
  value,
  path,
  readonly,
  onChange,
  onSave,
}: {
  value: string;
  path: string;
  readonly: boolean;
  onChange: (text: string) => void;
  onSave: () => void;
}) {
  const hostRef = useRef<HTMLDivElement>(null);
  const viewRef = useRef<EditorView | null>(null);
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

  return <div className="code-editor" ref={hostRef} />;
}
