use std::rc::Rc;

use crate::{
	frontend::{FrontendTask, FrontendTasks, SoundType},
	util::{
		cached_fetcher::{self, CoverArt},
		popup_manager::{MountPopupOnceParams, PopupHolder},
		steam_launch::{self, LaunchOption},
		steam_utils::{self, AppID, AppManifest},
	},
	views::{ViewTrait, ViewUpdateParams, game_cover},
};
use wgui::{
	assets::AssetPathRef,
	components::button::ComponentButton,
	globals::WguiGlobals,
	i18n::Translation,
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState, TemplateParams},
	task::Tasks,
	widget::{ConstructEssentials, label::WidgetLabel},
};
use wlx_common::async_executor::AsyncExecutor;

#[derive(Clone)]
enum Task {
	FillAppDetails(cached_fetcher::AppDetailsJSONData),
	SetCoverArt(Rc<CoverArt>),
	Launch,
	Choose(String),
}

pub struct Params<'a> {
	pub globals: &'a WguiGlobals,
	pub executor: AsyncExecutor,
	pub manifest: AppManifest,
	pub layout: &'a mut Layout,
	pub parent_id: WidgetID,
	pub frontend_tasks: &'a FrontendTasks,
	pub on_launched: Box<dyn FnOnce()>,
}

pub struct View {
	state: ParserState,
	globals: WguiGlobals,
	launch_options: Vec<LaunchOption>,
	tasks: Tasks<Task>,
	on_launched: Option<Box<dyn FnOnce()>>,
	frontend_tasks: FrontendTasks,

	game_cover_view_common: game_cover::ViewCommon,
	view_cover: game_cover::View,
	app_id: AppID,
}

impl ViewTrait for View {
	fn update(&mut self, par: &mut ViewUpdateParams) -> anyhow::Result<()> {
		while !self.tasks.is_empty() {
			for task in self.tasks.drain() {
				match task {
					Task::FillAppDetails(details) => self.action_fill_app_details(par.layout, details)?,
					Task::Launch => self.action_launch(),
					Task::Choose(kind) => {
						if let Err(e) = steam_launch::remember(&self.app_id, &kind) {
							log::error!("The way to start {} was not saved: {e:?}", self.app_id);
						}
						self.fill_launch_options(par.layout)?;
					}
					Task::SetCoverArt(cover_art) => {
						let _ = self
							.view_cover
							.set_cover_art(&mut self.game_cover_view_common, par.layout, &cover_art);
					}
				}
			}
		}

		Ok(())
	}
}

fn doc_params(globals: &WguiGlobals) -> ParseDocumentParams<'static> {
	ParseDocumentParams {
		globals: globals.clone(),
		path: AssetPathRef::BuiltIn("gui/view/game_launcher.xml"),
		extra: Default::default(),
	}
}

impl View {
	async fn fetch_details(tasks: Tasks<Task>, app_id: AppID) {
		let Some(details) = cached_fetcher::get_app_details_json(app_id).await else {
			return;
		};

		tasks.push(Task::FillAppDetails(details));
	}

	pub fn new(params: Params) -> anyhow::Result<Self> {
		let doc_params = &doc_params(params.globals);

		let state = wgui::parser::parse_from_assets(doc_params, params.layout, params.parent_id)?;

		{
			let mut label_title = state.fetch_widget_as::<WidgetLabel>(&params.layout.state, "label_title")?;
			label_title.set_text_simple(
				&mut params.globals.get(),
				Translation::from_raw_text(&params.manifest.name),
			);
		}

		let tasks = Tasks::new();

		// fetch details from the web
		let fut = View::fetch_details(tasks.clone(), params.manifest.app_id.clone());
		params.executor.spawn(fut).detach();

		let id_cover_art_parent = state.get_widget_id("cover_art_parent")?;
		let btn_launch = state.fetch_component_as::<ComponentButton>("btn_launch")?;

		tasks.handle_button(&btn_launch, Task::Launch);

		let view_cover = game_cover::View::new(game_cover::Params {
			ess: &mut ConstructEssentials {
				layout: params.layout,
				parent: id_cover_art_parent,
			},
			executor: &params.executor,
			manifest: &params.manifest,
			on_loaded: {
				let tasks = tasks.clone();
				Box::new(move |cover_art| {
					tasks.push(Task::SetCoverArt(Rc::new(cover_art)));
				})
			},
			scale: 1.5,
		})?;

		let mut view = Self {
			state,
			globals: params.globals.clone(),
			launch_options: steam_launch::choices(&params.manifest.app_id),
			tasks,
			on_launched: Some(params.on_launched),
			frontend_tasks: params.frontend_tasks.clone(),
			game_cover_view_common: game_cover::ViewCommon::new(params.globals.clone()),
			view_cover,
			app_id: params.manifest.app_id.clone(),
		};
		view.fill_launch_options(params.layout)?;
		Ok(view)
	}

	fn option_text(&self, option: &LaunchOption) -> String {
		let has_vr = self.launch_options.iter().any(|o| o.is_vr());
		let key = match option.kind.as_str() {
			"vr" => "GAME_LAUNCHER.IN_VR",
			"openxr" if self.launch_options.iter().any(|o| o.kind == "vr") => "GAME_LAUNCHER.IN_VR_OPENXR",
			"openxr" => "GAME_LAUNCHER.IN_VR",
			"default" if has_vr => "GAME_LAUNCHER.ON_DESKTOP",
			_ if has_vr && option.no_vr => "GAME_LAUNCHER.ON_DESKTOP",
			_ if !option.description.is_empty() => return option.description.clone(),
			"default" => "GAME_LAUNCHER.NORMAL",
			kind => return kind.to_string(),
		};
		self.globals.i18n().translate(key).to_string()
	}

	/// The ways to start the game that Steam would ask about; nothing is shown if it has nothing to ask
	fn fill_launch_options(&mut self, layout: &mut Layout) -> anyhow::Result<()> {
		let parent = self.state.get_widget_id("launch_options")?;
		layout.remove_children(parent);
		if self.launch_options.is_empty() {
			return Ok(());
		}
		let doc_params = &doc_params(&self.globals);
		let chosen = steam_launch::current(&self.app_id, &self.launch_options);
		let mut buttons: Vec<(String, String)> =
			self.launch_options.iter().map(|o| (o.kind.clone(), self.option_text(o))).collect();
		buttons.push((steam_launch::ASK.into(), self.globals.i18n().translate("GAME_LAUNCHER.ASK").to_string()));

		self.state.instantiate_template(doc_params, "LaunchOptions", layout, parent, TemplateParams::new())?;
		let row = self.state.get_widget_id("launch_options_row")?;
		for (kind, text) in buttons {
			let selected = kind == chosen;
			let id = format!("launch_option_{kind}");
			let mut p = TemplateParams::new();
			p.insert("id", &id);
			p.insert("text", &text);
			p.insert("border", if selected { "primary" } else { "outline" });
			p.insert("color", if selected { "background_contrast" } else { "background_contrast(transparent)" });
			p.insert("text_color", if selected { "primary" } else { "on_background_variant" });
			self.state.instantiate_template(doc_params, "ChoiceButton", layout, row, p)?;
			self
				.tasks
				.handle_button(&self.state.fetch_component_as::<ComponentButton>(&id)?, Task::Choose(kind));
		}
		Ok(())
	}

	fn action_fill_app_details(
		&mut self,
		layout: &mut Layout,
		mut details: cached_fetcher::AppDetailsJSONData,
	) -> anyhow::Result<()> {
		{
			let mut c = layout.common();
			let label_author = self.state.fetch_widget(c.state, "label_author")?.widget;
			let label_description = self.state.fetch_widget(c.state, "label_description")?.widget;

			if let Some(developer) = details.developers.pop() {
				label_author
					.cast::<WidgetLabel>()?
					.set_text(&mut c, Translation::from_raw_text_string(developer));
			}

			let desc = if let Some(desc) = &details.short_description {
				Some(desc)
			} else if let Some(desc) = &details.detailed_description {
				Some(desc)
			} else {
				None
			};

			if let Some(desc) = desc {
				label_description
					.cast::<WidgetLabel>()?
					.set_text(&mut c, Translation::from_raw_text(desc));
			}
		}

		Ok(())
	}

	fn action_launch(&mut self) {
		match steam_utils::launch(&self.app_id) {
			Ok(_) => {
				self
					.frontend_tasks
					.push(FrontendTask::PushToast(Translation::from_translation_key(
						"GAME_LAUNCHED",
					)));
				self.frontend_tasks.push(FrontendTask::PlaySound(SoundType::Launch));
			}
			Err(e) => {
				self
					.frontend_tasks
					.push(FrontendTask::PushToast(Translation::from_raw_text_string(format!(
						"Failed to launch: {:?}",
						e
					))));
			}
		}

		if let Some(on_launched) = self.on_launched.take() {
			on_launched();
		}
	}
}

pub fn mount_popup(
	frontend_tasks: FrontendTasks,
	executor: AsyncExecutor,
	globals: WguiGlobals,
	manifest: AppManifest,
	popup: PopupHolder<View>,
) {
	frontend_tasks
		.clone()
		.push(FrontendTask::MountPopupOnce(MountPopupOnceParams::new(
			Translation::from_raw_text(&manifest.name),
			Box::new(move |data| {
				let on_launched = popup.get_close_callback(data.layout);
				let view = View::new(Params {
					manifest: manifest.clone(),
					executor: executor.clone(),
					globals: &globals,
					layout: data.layout,
					parent_id: data.id_content,
					frontend_tasks: &frontend_tasks,
					on_launched,
				})?;

				popup.set_view(data.handle, view, None);
				Ok(popup.get_close_callback(data.layout))
			}),
			Default::default(), /* extra */
		)));
}
