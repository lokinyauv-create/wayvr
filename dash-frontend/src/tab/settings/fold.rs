//! Every category of the settings is a folder: tap its title to fold or unfold it (like the menus in VRChat).
//! Created with Claude (AI).

use std::{cell::Cell, rc::Rc};

use wgui::{
	event::{CallbackDataCommon, EventListenerKind},
	widget::EventResult,
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
};

/// `root` holds the categories; the first two children of each are the title and the line under it.
pub fn make_folders(
	layout: &mut Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	root: WidgetID,
	start_folded: bool,
) -> anyhow::Result<()> {
	for (n, cat) in layout.child_widget_ids(root).into_iter().enumerate() {
		let kids = layout.child_widget_ids(cat);
		if kids.len() < 3 {
			continue; // nothing to fold
		}
		let title = kids[0];
		let body: Vec<WidgetID> = kids[2..].to_vec();

		let open_id = format!("fold_open_{n}");
		let shut_id = format!("fold_shut_{n}");
		for (id, text) in [(&open_id, "\u{25BE}"), (&shut_id, "\u{25B8}")] {
			let mut p = TemplateParams::new();
			p.insert("id", id);
			p.insert("text", text);
			parser_state.instantiate_template(doc_params, "FoldMark", layout, title, p)?;
		}
		let open_mark = parser_state.get_widget_id(&open_id)?;
		let shut_mark = parser_state.get_widget_id(&shut_id)?;

		let folded = Rc::new(Cell::new(start_folded));
		let apply = {
			let body = body.clone();
			move |common: &mut CallbackDataCommon, folded: bool| {
				for b in &body {
					common.alterables.set_widget_visible(*b, !folded);
				}
				common.alterables.set_widget_visible(open_mark, !folded);
				common.alterables.set_widget_visible(shut_mark, folded);
				common.alterables.mark_redraw();
			}
		};
		// initial state: through the same style requests, applied on the next layout pass
		apply(&mut layout.common(), start_folded);

		layout.add_event_listener::<(), ()>(
			title,
			EventListenerKind::MousePress,
			Box::new(move |common, _data, (), ()| {
				let now = !folded.get();
				folded.set(now);
				apply(common, now);
				Ok(EventResult::Consumed)
			}),
		);
	}
	Ok(())
}
