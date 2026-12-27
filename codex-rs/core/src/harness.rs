//! Apply the harness at step capture. Leave the original session instructions
//! intact so switching back to Codex and forking retain their original provenance.
use crate::session::turn_context::TurnContext;
use codex_protocol::models::BaseInstructions;
use codex_protocol::models::BaseInstructionsProvenance;

pub(crate) const MINIMAL_INSTRUCTIONS: &str = "Help the user with their code. Inspect the workspace before editing. Use available shell and patch tools for focused changes. Check the result and report what changed, what you verified and any remaining uncertainty.";

impl TurnContext {
    pub(crate) fn uses_minimal_harness(&self, model: &str) -> bool {
        // Internal jobs and workers have their own prompt and tool contracts.
        !self.session_source.is_non_root_agent() && self.config.harness.uses_minimal(model)
    }

    pub(crate) fn harness_instructions(
        &self,
        model: &str,
        mut base: BaseInstructions,
    ) -> BaseInstructions {
        if self.uses_minimal_harness(model)
            && matches!(
                base.provenance,
                Some(BaseInstructionsProvenance::Model { .. })
            )
        {
            base.text = MINIMAL_INSTRUCTIONS.to_owned();
        }
        base
    }
}
