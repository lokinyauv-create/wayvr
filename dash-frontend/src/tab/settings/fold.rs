//! Every category of the settings is a folder: tap its title to fold or unfold it (like the menus in VRChat).
//! Created with Claude (AI).

use std::{cell::{Cell, RefCell}, rc::Rc};

use wgui::{
	event::{CallbackDataCommon, EventListenerKind},
	widget::EventResult,
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
};

fn state_path() -> std::path::PathBuf {
	wlx_common::config_io::get_config_root().join("settings_folds.json")
}

/// which folders were left open (by position), remembered between runs
fn load_open() -> Vec<bool> {
	std::fs::read_to_string(state_path())
		.ok()
		.and_then(|t| serde_json::from_str(&t).ok())
		.unwrap_or_default()
}

fn save_open(all: &[(Rc<Cell<bool>>, Apply)]) {
	let open: Vec<bool> = all.iter().map(|(f, _)| !f.get()).collect();
	if let Ok(t) = serde_json::to_string(&open) {
		let _ = std::fs::write(state_path(), t);
	}
}

type Apply = Rc<dyn Fn(&mut CallbackDataCommon, bool)>;

/// `root` holds the categories; the first two children of each are the title and the line under it.
pub fn make_folders(
	layout: &mut Layout,
	parser_state: &mut ParserState,
	doc_params: &ParseDocumentParams,
	root: WidgetID,
	start_folded: bool,
) -> anyhow::Result<()> {
	let was_open = load_open();
	let all: Rc<RefCell<Vec<(Rc<Cell<bool>>, Apply)>>> = Rc::default();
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

		let start_folded = !was_open.get(n).copied().unwrap_or(!start_folded);
		let folded = Rc::new(Cell::new(start_folded));
		let apply: Apply = Rc::new({
			let body = body.clone();
			move |common: &mut CallbackDataCommon, folded: bool| {
				for b in &body {
					common.alterables.set_widget_visible(*b, !folded);
				}
				common.alterables.set_widget_visible(open_mark, !folded);
				common.alterables.set_widget_visible(shut_mark, folded);
				common.alterables.mark_redraw();
			}
		});
		// initial state: through the same style requests, applied on the next layout pass
		apply(&mut layout.common(), start_folded);

		all.borrow_mut().push((folded.clone(), apply.clone()));
		let me = all.borrow().len() - 1;
		let all = all.clone();
		layout.add_event_listener::<(), ()>(
			title,
			EventListenerKind::MousePress,
			Box::new(move |common, _data, (), ()| {
				let now = !all.borrow()[me].0.get();
				{
					let all = all.borrow();
					all[me].0.set(now);
					(all[me].1)(common, now);
					save_open(&all);
				}
				Ok(EventResult::Consumed)
			}),
		);
	}
	Ok(())
}
