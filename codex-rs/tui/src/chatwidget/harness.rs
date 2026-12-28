use super::*;
use codex_config::harness::Harness;

impl ChatWidget {
    pub(super) fn open_harness_popup(&mut self) {
        if self.thread_params_mode != crate::ThreadParamsMode::Embedded {
            self.add_error_message("Harness selection is available in local chats only.".into());
            return;
        }
        // The selected provider can change before the next session refresh.
        let provider = self
            .config
            .model_providers
            .get(&self.config.model_provider_id);
        let active = self
            .config
            .harness
            .resolve(self.current_model(), provider)
            .definition()
            .label;
        let items = std::iter::once((
            Harness::Auto,
            "Auto",
            "Follow the model selected with /model",
        ))
        .chain(Harness::MODES.into_iter().map(|mode| {
            let definition = mode.definition();
            (
                definition.selection,
                definition.label,
                definition.description,
            )
        }))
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
