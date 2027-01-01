use std::{
	collections::HashMap,
	rc::Rc,
	sync::mpsc,
	time::{Duration, Instant, SystemTime},
};

use wgui::{
	assets::AssetPathRef,
	components::button::ComponentButton,
	globals::WguiGlobals,
	i18n::Translation,
	layout::{Layout, WidgetID},
	parser::{Fetchable, ParseDocumentParams, ParserState},
	task::Tasks,
	widget::{
		ConstructEssentials,
		label::{WidgetLabel, WidgetLabelParams},
	},
};
use wlx_common::async_executor::AsyncExecutor;

use crate::{
	frontend::FrontendTasks,
	util::{
		cached_fetcher::{self, CoverArt},
		popup_manager::PopupHolder,
		steam_utils::{self, AppID, SteamUtils},
	},
	views::{self, ViewTrait, ViewUpdateParams, game_cover},
};

#[derive(Clone)]
enum Task {
	AppManifestClicked(steam_utils::AppManifest),
	SetCoverArt(AppID, Rc<CoverArt>),
	LoadManifests,
	FillPage(u32),
	PrevPage,
	NextPage,
}

pub struct Params<'a> {
	pub globals: WguiGlobals,
	pub executor: AsyncExecutor,
	pub frontend_tasks: FrontendTasks,
	pub layout: &'a mut Layout,
	pub parent_id: WidgetID,
	pub steam_utils: &'a SteamUtils,
}

const MAX_GAMES_PER_PAGE: u32 = 30;

pub struct GameCoverCell {
	view_cover: game_cover::View,
}

pub struct View {
	#[allow(dead_code)]
	parser_state: ParserState,
	tasks: Tasks<Task>,
	frontend_tasks: FrontendTasks,
	globals: WguiGlobals,
	id_list_parent: WidgetID,
	game_cover_view_common: game_cover::ViewCommon,
	executor: AsyncExecutor,
	mounted_game_covers: HashMap<AppID, GameCoverCell>,
	all_manifests: Vec<steam_utils::AppManifest>,
	cur_page: u32,
	page_count: u32,
	id_label_page: WidgetID,
	view_launcher: PopupHolder<views::game_launcher::View>,
	steam_utils: SteamUtils,
	/// what the list on the screen was made from, looked at again every `LOOK_EVERY`
	manifests_stamp: u64,
	cover_stamps: Vec<Option<SystemTime>>,
	looked_at: Instant,
	look: Option<mpsc::Receiver<Look>>,
}

struct Look {
	manifests_stamp: u64,
	manifests: Option<Vec<steam_utils::AppManifest>>, // only if the stamp changed
	page: Vec<AppID>,
	cover_stamps: Vec<Option<SystemTime>>,
}

/// how often an open list looks whether Steam has changed something
const LOOK_EVERY: Duration = Duration::from_secs(5);

impl ViewTrait for View {
	fn update(&mut self, par: &mut ViewUpdateParams) -> anyhow::Result<()> {
		if let Some(look) = self.look.as_ref().and_then(|rx| rx.try_recv().ok()) {
			self.look = None;
			self.looked_at = Instant::now();
			self.take_look(look);
		} else if self.look.is_none() && self.looked_at.elapsed() > LOOK_EVERY {
			self.start_look();
		}
		while !self.tasks.is_empty() {
			for task in self.tasks.drain() {
				match task {
					Task::LoadManifests => self.load_manifests(),
					Task::FillPage(page_idx) => self.fill_page(par.layout, par.executor, page_idx)?,
					Task::AppManifestClicked(manifest) => self.action_app_manifest_clicked(manifest)?,
					Task::SetCoverArt(app_id, cover_art) => self.set_cover_art(par.layout, app_id, cover_art),
					Task::PrevPage => self.page_prev(),
					Task::NextPage => self.page_next(),
				}
			}
		}

		self.view_launcher.update(par)?;
		Ok(())
	}
}

impl View {
	pub fn new(params: Params) -> anyhow::Result<Self> {
		let doc_params = &ParseDocumentParams {
			globals: params.globals.clone(),
			path: AssetPathRef::BuiltIn("gui/view/game_list.xml"),
			extra: Default::default(),
		};

		let parser_state = wgui::parser::parse_from_assets(doc_params, params.layout, params.parent_id)?;
		let list_parent = parser_state.fetch_widget(&params.layout.state, "list_parent")?;
		let id_label_page = parser_state.get_widget_id("label_page")?;

		let tasks = Tasks::new();

		tasks.handle_button(
			&parser_state.fetch_component_as::<ComponentButton>("btn_prev")?,
			Task::PrevPage,
		);

		tasks.handle_button(
			&parser_state.fetch_component_as::<ComponentButton>("btn_next")?,
			Task::NextPage,
		);

		tasks.push(Task::LoadManifests);

		Ok(Self {
			parser_state,
			tasks,
			frontend_tasks: params.frontend_tasks,
			globals: params.globals.clone(),
			id_list_parent: list_parent.id,
			mounted_game_covers: HashMap::new(),
			game_cover_view_common: game_cover::ViewCommon::new(params.globals.clone()),
			executor: params.executor,
			all_manifests: Vec::new(),
			cur_page: 0,
			page_count: 0,
			id_label_page,
			view_launcher: Default::default(),
			steam_utils: params.steam_utils.clone(),
			manifests_stamp: 0,
			cover_stamps: Vec::new(),
			looked_at: Instant::now(),
			look: None,
		})
	}
}

fn fill_game_list(
	ess: &mut ConstructEssentials,
	executor: &AsyncExecutor,
	mounted_game_covers: &mut HashMap<AppID, GameCoverCell>,
	manifests: &[steam_utils::AppManifest],
	tasks: &Tasks<Task>,
) -> anyhow::Result<()> {
	for manifest in manifests {
		let on_loaded = {
			let app_id = manifest.app_id.clone();
			let tasks = tasks.clone();
			Box::new(move |cover_art: CoverArt| {
				tasks.push(Task::SetCoverArt(app_id, Rc::from(cover_art)));
			})
		};

		let view_cover = game_cover::View::new(game_cover::Params {
			ess,
			executor,
			manifest,
			on_loaded,
			scale: 1.0,
		})?;

		view_cover.button.on_click({
			let tasks = tasks.clone();
			let manifest = manifest.clone();
			Rc::new(move |_, _| {
				tasks.push(Task::AppManifestClicked(manifest.clone()));
				Ok(())
			})
		});

		mounted_game_covers.insert(manifest.app_id.clone(), GameCoverCell { view_cover });
	}

	Ok(())
}

impl View {
	/// Looks at the files of Steam in a thread of its own (a slow disk must not hold up the headset)
	fn start_look(&mut self) {
		let (tx, rx) = mpsc::channel();
		let steam_utils = self.steam_utils.clone();
		let old_stamp = self.manifests_stamp;
		let page: Vec<AppID> = self.page_manifests(self.cur_page).iter().map(|m| m.app_id.clone()).collect();
		std::thread::spawn(move || {
			let manifests_stamp = steam_utils.manifests_stamp();
			let manifests = (manifests_stamp != old_stamp)
				.then(|| steam_utils.list_installed_games(steam_utils::GameSortMethod::PlayDateDesc).ok())
				.flatten();
			let cover_stamps = page.iter().map(|id| cached_fetcher::cover_stamp(id)).collect();
			let _ = tx.send(Look { manifests_stamp, manifests, page, cover_stamps });
		});
		self.look = Some(rx);
	}

	/// Steam installed, removed or renamed a game, or got a new cover: the page is filled again. Nothing is
	/// touched otherwise (a download writes its manifest all the time)
	fn take_look(&mut self, look: Look) {
		if let Some(now) = look.manifests {
			self.manifests_stamp = look.manifests_stamp;
			let same = now.len() == self.all_manifests.len()
				&& now.iter().zip(&self.all_manifests).all(|(a, b)| a.app_id == b.app_id && a.name == b.name);
			if !same {
				log::info!("game list: Steam has changed, {} games now", now.len());
				self.set_manifests(now);
				self.tasks.push(Task::FillPage(self.cur_page));
				return;
			}
		}
		// (another page may have been opened meanwhile)
		let same_page = self.page_manifests(self.cur_page).iter().map(|m| &m.app_id).eq(look.page.iter());
		if same_page && self.cover_stamps != look.cover_stamps {
			log::info!("game list: Steam has new covers");
			self.tasks.push(Task::FillPage(self.cur_page));
		}
	}

	fn page_manifests(&self, page_idx: u32) -> &[steam_utils::AppManifest] {
		let n = self.all_manifests.len() as u32;
		let (from, to) = ((page_idx * MAX_GAMES_PER_PAGE).min(n), ((page_idx + 1) * MAX_GAMES_PER_PAGE).min(n));
		&self.all_manifests[from as usize..to as usize]
	}

	fn page_cover_stamps(&self) -> Vec<Option<SystemTime>> {
		self.page_manifests(self.cur_page).iter().map(|m| cached_fetcher::cover_stamp(&m.app_id)).collect()
	}

	fn set_manifests(&mut self, manifests: Vec<steam_utils::AppManifest>) {
		self.page_count = (manifests.len() as u32).div_ceil(MAX_GAMES_PER_PAGE).max(1);
		self.cur_page = self.cur_page.min(self.page_count - 1);
		self.all_manifests = manifests;
	}

	fn load_manifests(&mut self) {
		self.manifests_stamp = self.steam_utils.manifests_stamp();
		match self
			.steam_utils
			.list_installed_games(steam_utils::GameSortMethod::PlayDateDesc)
		{
			Ok(manifests) => {
				self.set_manifests(manifests);
				self.tasks.push(Task::FillPage(self.cur_page));
			}
			Err(e) => {
				log::error!("Failed to list installed games: {e:?}");
			}
		}
	}

	fn page_prev(&mut self) {
		if self.cur_page == 0 {
			return;
		}

		self.cur_page -= 1;
		self.tasks.push(Task::FillPage(self.cur_page));
	}

	fn page_next(&mut self) {
		if self.cur_page + 1 >= self.page_count {
			return;
		}
		self.cur_page += 1;
		self.tasks.push(Task::FillPage(self.cur_page));
	}

	fn fill_page(&mut self, layout: &mut Layout, executor: &AsyncExecutor, page_idx: u32) -> anyhow::Result<()> {
		layout.remove_children(self.id_list_parent);
		self.mounted_game_covers.clear();

		self.cover_stamps = self.page_cover_stamps();
		let page_manifests = self.page_manifests(page_idx).to_vec();

		let mut text: Option<Translation> = None;

		if page_manifests.is_empty() {
			text = Some(Translation::from_translation_key("GAME_LIST.NO_GAMES_FOUND"))
		}

		// set page text
		{
			let mut c = layout.common();
			let mut widget = c.state.widgets.cast_as::<WidgetLabel>(self.id_label_page)?;
			widget.set_text(
				&mut c,
				Translation::from_raw_text_string(format!("{}/{}", self.cur_page + 1, self.page_count)),
			);
		}

		fill_game_list(
			&mut ConstructEssentials {
				layout,
				parent: self.id_list_parent,
			},
			executor,
			&mut self.mounted_game_covers,
			&page_manifests,
			&self.tasks,
		)?;

		if let Some(text) = text.take() {
			let label = WidgetLabel::create(
				&mut layout.state,
				WidgetLabelParams {
					content: text,
					..Default::default()
				},
			);
			layout.add_child(self.id_list_parent, label, Default::default())?;
		}

		Ok(())
	}

	fn set_cover_art(&mut self, layout: &mut Layout, app_id: AppID, cover_art: Rc<CoverArt>) {
		let Some(cover) = &mut self.mounted_game_covers.get_mut(&app_id) else {
			return;
		};

		if let Err(e) = cover
			.view_cover
			.set_cover_art(&mut self.game_cover_view_common, layout, &cover_art)
		{
			log::error!("{:?}", e);
		};
	}

	fn action_app_manifest_clicked(&mut self, manifest: steam_utils::AppManifest) -> anyhow::Result<()> {
		// pick mode (from the "Зона" settings): add the game to the play space games, do not launch it
		if crate::util::pick_mode::active(crate::util::pick_mode::Kind::Steam) {
			crate::util::pick_mode::commit(&manifest.name, vec![format!("appid={} ", manifest.app_id)]);
			self.frontend_tasks.push(crate::frontend::FrontendTask::PushToast(
				wgui::i18n::Translation::from_raw_text(&format!("Додано: {}", manifest.name)),
			));
			self.frontend_tasks.push(crate::frontend::FrontendTask::SetTab(crate::tab::TabType::Settings));
			return Ok(());
		}
		views::game_launcher::mount_popup(
			self.frontend_tasks.clone(),
			self.executor.clone(),
			self.globals.clone(),
			manifest,
			self.view_launcher.clone(),
		);

		Ok(())
	}
}
