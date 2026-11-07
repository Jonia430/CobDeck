use super::*;

impl CobDeckApp {
    /// Where the caret is right now, if Alt+Left could come back to it. Diff
    /// and commit views are rendered on demand, so they are not positions the
    /// history can restore.
    pub(in crate::app) fn nav_position(&self) -> Option<NavPosition> {
        self.position_of(self.active_editor)
    }

    pub(in crate::app) fn position_of(&self, index: usize) -> Option<NavPosition> {
        let file = self.editors.get(index)?;
        if file.read_only {
            return None;
        }
        let (line, column) = file.cursor_line_column();
        Some(NavPosition {
            path: file.path.clone(),
            line,
            column,
        })
    }

    /// Remember the caret before a deliberate jump (opening a file, a click,
    /// a palette result) so Alt+Left can retrace it.
    pub(in crate::app) fn remember_position(&mut self, target: &NavPosition) {
        let current = self.nav_position();
        self.nav.note(current, target);
    }

    pub(in crate::app) fn navigate_back(&mut self, cx: &mut Context<Self>) {
        let current = self.nav_position();
        if let Some(target) = self.nav.go_back(current) {
            self.navigate_to(&target, cx);
        }
    }

    pub(in crate::app) fn navigate_forward(&mut self, cx: &mut Context<Self>) {
        let current = self.nav_position();
        if let Some(target) = self.nav.go_forward(current) {
            self.navigate_to(&target, cx);
        }
    }

    pub(in crate::app) fn navigate_to(&mut self, target: &NavPosition, cx: &mut Context<Self>) {
        if let Some(index) = self
            .editors
            .iter()
            .position(|file| file.path == target.path)
        {
            self.active_editor = index;
            if let Some(file) = self.active_file_mut() {
                file.cursor = line_column_offset(&file.text, target.line, target.column);
            }
            self.focus_editor_pending = true;
            self.reveal_editor_cursor();
            cx.notify();
            return;
        }
        self.open_service_path(
            &target.path,
            Some(target.line + 1),
            target.column,
            false,
            cx,
        );
    }
}
