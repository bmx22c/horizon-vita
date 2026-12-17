use super::*;

/// Helpers for native mods, kept as stable as the hook points.
// Native mods use these; nothing in Horizon does.
#[allow(dead_code)]
impl Game<'_> {
    /// The id of the item in the slot under the pointer on the open container screen
    /// (`AbstractContainerScreen.getHoveredSlot().getItem()`), None over no slot or an empty one.
    pub(in crate::game) fn screen_hovered_item(&self) -> Option<mod_api::ItemKey> {
        let size = self.surface_size()?;
        let batch = HudBatch::new(size, self.settings.gui_scale_inputs());
        let slot = self.slot_at(&batch, self.cursor.0, self.cursor.1)?;
        mod_api::__private::item_key(&self.slot_view(slot)?.item)
    }
}
