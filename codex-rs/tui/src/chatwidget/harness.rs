use super::*;
use codex_config::harness::Harness;

impl ChatWidget {
    pub(super) fn open_harness_popup(&mut self) {
        if self.thread_params_mode != crate::ThreadParamsMode::Embedded {
            self.add_error_message("Harness selection is available in local chats only.".into());
            return;
        }
        let active = if self.config.harness.uses_minimal(self.current_model()) {
            "minimal"
        } else {
            "codex"
        };
        let items = [
            (
                Harness::Auto,
                "auto",
                "Follow the model selected with /model",
            ),
            (
                Harness::Codex,
                "codex",
                "Use the full upstream prompt and tools",
            ),
            (
                Harness::Minimal,
                "minimal",
                "Use a short prompt and shell and patch tools",
            ),
        ]
        .into_iter()
        .map(|(harness, name, description)| SelectionItem {
            name: name.into(),
            description: Some(description.into()),
            is_current: self.config.harness == harness,
            actions: vec![Box::new(move |tx| {
                tx.send(AppEvent::NewHarnessSession(harness))
            })],
            dismiss_on_select: true,
            ..Default::default()
        })
        .collect();
        self.bottom_pane.show_selection_view(SelectionViewParams {
            title: Some(format!("Active harness · {active}")),
            subtitle: Some("Choose a harness to start a new local chat with /new defaults.".into()),
            items,
            footer_hint: Some(standard_popup_hint_line()),
            ..SelectionViewParams::picker()
        });
        self.request_redraw();
    }
}
