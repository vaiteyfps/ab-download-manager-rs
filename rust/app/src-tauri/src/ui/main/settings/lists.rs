//! The settings that are lists: the categories, and the rules of the speed schedule.

use super::super::super::generated::{CategoryRow, Preferences, RuleRow};
use super::super::super::window::choose_folder;
use super::super::super::{file_kind, spawn, text};
use super::super::models::update;
use super::super::schedule::toggled;
use super::super::{Main, to_index};
use abdm_core::{Category, MAX_SPEED_RULES, Settings, SpeedRule, Weekdays};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

const MAX_CATEGORIES: usize = 64;
const KB: u64 = 1024;
const BAD_TIME: &str = "This is not a time. Write it like 09:30.";
const BAD_LIMIT: &str = "The limit is a number of KB/s, or empty for no limit.";
const NO_DAY: &str = "At least one day is needed.";

/// What the lists show.
#[derive(Default)]
pub(super) struct Lists {
    categories: Rc<VecModel<CategoryRow>>,
    rules: Rc<VecModel<RuleRow>>,
    /// The rules as they are shown, with what is wrong about them.
    shown: RefCell<Vec<(SpeedRule, Option<&'static str>)>>,
    problems: RefCell<HashMap<usize, &'static str>>,
}

impl Lists {
    pub(super) fn forget_problems(&self) {
        self.problems.borrow_mut().clear();
    }
}

impl Main {
    pub(super) fn connect_lists(self: &Rc<Self>) {
        let page = self.window.global::<Preferences>();
        page.set_categories(ModelRc::from(Rc::clone(&self.settings.lists.categories) as Rc<dyn Model<Data = CategoryRow>>));
        page.set_rules(ModelRc::from(Rc::clone(&self.settings.lists.rules) as Rc<dyn Model<Data = RuleRow>>));

        page.on_add_category(self.handler(|main| main.change_settings(add_category)));
        page.on_remove_category(self.handler_with(|main, row: i32| {
            main.change_settings(move |settings| {
                if to_index(row) < settings.categories.len() {
                    settings.categories.remove(to_index(row));
                }
            });
        }));
        page.on_reset_category_folder(self.handler_with(|main, row: i32| main.change_category(row, |category| category.folder = None)));
        page.on_choose_category_folder(self.handler_with(Self::choose_category_folder));
        let main = Rc::downgrade(self);
        page.on_rename_category(move |row, name| {
            if let Some(main) = main.upgrade() {
                main.rename_category(row, name.trim());
            }
        });
        let main = Rc::downgrade(self);
        page.on_set_extensions(move |row, extensions| {
            if let Some(main) = main.upgrade() {
                let extensions = words(&extensions);
                main.change_category(row, move |category| category.extensions.clone_from(&extensions));
            }
        });

        page.on_add_rule(self.handler(|main| {
            main.change_settings(|settings| {
                if settings.speed_schedule.len() < MAX_SPEED_RULES {
                    settings.speed_schedule.push(SpeedRule { days: (0..5).collect::<Weekdays>(), ..SpeedRule::default() });
                }
            });
        }));
        page.on_remove_rule(self.handler_with(|main, row: i32| {
            main.settings.lists.forget_problems();
            main.change_settings(move |settings| {
                if to_index(row) < settings.speed_schedule.len() {
                    settings.speed_schedule.remove(to_index(row));
                }
            });
        }));
        let main = Rc::downgrade(self);
        page.on_toggle_rule_day(move |row, day| {
            if let Some(main) = main.upgrade() {
                let rule = main.settings.settings.borrow().speed_schedule.get(to_index(row)).cloned();
                let days = rule.map(|rule| toggled(rule.days, day)).filter(|days| !days.is_empty());
                main.change_rule(row, days.ok_or(NO_DAY), |rule, days| rule.days = days);
            }
        });
        let main = Rc::downgrade(self);
        page.on_set_rule_start(move |row, time: SharedString| {
            if let Some(main) = main.upgrade() {
                main.change_rule(row, text::parse_time(&time).ok_or(BAD_TIME), |rule, minute| rule.start_minute = minute);
            }
        });
        let main = Rc::downgrade(self);
        page.on_set_rule_end(move |row, time: SharedString| {
            if let Some(main) = main.upgrade() {
                main.change_rule(row, text::parse_time(&time).ok_or(BAD_TIME), |rule, minute| rule.end_minute = minute);
            }
        });
        let main = Rc::downgrade(self);
        page.on_set_rule_limit(move |row, limit: SharedString| {
            if let Some(main) = main.upgrade() {
                let limit = text::parse_number(&limit).ok_or(BAD_LIMIT);
                main.change_rule(row, limit, |rule, limit| rule.limit = limit.saturating_mul(KB));
            }
        });
    }

    pub(super) fn show_lists(&self) {
        let settings = self.settings.settings.borrow();
        let lists = &self.settings.lists;
        self.window.global::<Preferences>().set_sorted(settings.category_subfolders);
        update(&lists.categories, settings.categories.iter().map(|category| category_row(category, &settings)).collect());

        let problems = lists.problems.borrow();
        let rules = settings.speed_schedule.iter().enumerate().map(|(index, rule)| (rule.clone(), problems.get(&index).copied()));
        let rules: Vec<_> = rules.collect();
        let mut shown = lists.shown.borrow_mut();
        while lists.rules.row_count() > rules.len() {
            lists.rules.remove(lists.rules.row_count() - 1);
        }
        for (index, rule) in rules.iter().enumerate() {
            if index >= lists.rules.row_count() {
                lists.rules.push(rule_row(rule));
            } else if shown.get(index) != Some(rule) {
                lists.rules.set_row_data(index, rule_row(rule));
            }
        }
        *shown = rules;
    }

    fn change_category(self: &Rc<Self>, row: i32, change: impl Fn(&mut Category) + Send + 'static) {
        self.change_settings(move |settings| {
            if let Some(category) = settings.categories.get_mut(to_index(row)) {
                change(category);
            }
        });
    }

    fn rename_category(self: &Rc<Self>, row: i32, name: &str) {
        let is_taken = {
            let settings = self.settings.settings.borrow();
            let mut others = settings.categories.iter().enumerate().filter(|(index, _)| *index != to_index(row));
            others.any(|(_, category)| category.name.eq_ignore_ascii_case(name))
        };
        if name.is_empty() || is_taken {
            self.complain(if is_taken { "There is a category with this name already." } else { "A category needs a name." });
            // The old name comes back.
            self.settings.lists.categories.set_vec(Vec::new());
            self.show_lists();
            return;
        }
        let name = name.to_owned();
        self.change_category(row, move |category| category.name.clone_from(&name));
    }

    fn choose_category_folder(self: &Rc<Self>, row: i32) {
        let main = Rc::clone(self);
        spawn(async move {
            let start = {
                let settings = main.settings.settings.borrow();
                settings.categories.get(to_index(row)).map(|category| settings.folder_of(category))
            };
            let Some(start) = start else { return };
            if let Some(folder) = choose_folder(main.window.window(), &start).await {
                main.change_category(row, move |category| category.folder = Some(folder.clone()));
            }
        });
    }

    /// Change a rule with a value that was typed, or say what is wrong with that.
    fn change_rule<T: Clone + Send + 'static>(
        self: &Rc<Self>,
        row: i32,
        value: Result<T, &'static str>,
        change: impl Fn(&mut SpeedRule, T) + Send + 'static,
    ) {
        let row = to_index(row);
        match value {
            Ok(value) => {
                self.settings.lists.problems.borrow_mut().remove(&row);
                self.change_settings(move |settings| {
                    if let Some(rule) = settings.speed_schedule.get_mut(row) {
                        change(rule, value.clone());
                    }
                });
            }
            Err(problem) => {
                self.settings.lists.problems.borrow_mut().insert(row, problem);
                self.show_lists();
            }
        }
    }
}

fn category_row(category: &Category, settings: &Settings) -> CategoryRow {
    CategoryRow {
        kind: file_kind::of_category(category),
        name: category.name.as_str().into(),
        extensions: category.extensions.join(" ").into(),
        folder: settings.folder_of(category).display().to_string().into(),
        own_folder: category.folder.is_some(),
    }
}

fn rule_row((rule, problem): &(SpeedRule, Option<&'static str>)) -> RuleRow {
    RuleRow {
        days: ModelRc::new((0..7).map(|day| rule.days.contains(day)).collect::<VecModel<bool>>()),
        start: text::time(rule.start_minute).into(),
        end: text::time(rule.end_minute).into(),
        limit: if rule.limit > 0 { (rule.limit / KB).to_string() } else { String::new() }.into(),
        problem: problem.unwrap_or_default().into(),
    }
}

/// Add a category for the user to name.
fn add_category(settings: &mut Settings) {
    if settings.categories.len() >= MAX_CATEGORIES {
        return;
    }
    let mut names = ["New category".to_owned()].into_iter().chain((2..).map(|number| format!("New category {number}")));
    let is_free = |name: &String| !settings.categories.iter().any(|category| category.name == *name);
    if let Some(name) = names.find(is_free) {
        settings.categories.push(Category::new(&name, &[]));
    }
}

/// File types, separated by spaces or commas.
fn words(text: &str) -> Vec<String> {
    text.split([' ', ',', ';', '\t'])
        .map(|word| word.trim_start_matches(['*', '.']))
        .filter(|word| !word.is_empty())
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_types_can_be_written_in_many_ways() {
        assert_eq!(words("zip, .rar;*.7z  tar"), ["zip", "rar", "7z", "tar"]);
        assert!(words(" , ").is_empty());
    }

    #[test]
    fn new_categories_get_a_free_name() {
        let mut settings = Settings::default();
        let before = settings.categories.len();
        add_category(&mut settings);
        add_category(&mut settings);
        let names: Vec<&str> = settings.categories[before..].iter().map(|category| category.name.as_str()).collect();
        assert_eq!(names, ["New category", "New category 2"]);
        for _ in 0..200 {
            add_category(&mut settings);
        }
        assert_eq!(settings.categories.len(), MAX_CATEGORIES);
    }

    #[test]
    fn a_category_shows_its_folder() {
        let mut settings = Settings { default_folder: r"C:\Down".into(), ..Settings::default() };
        settings.categories[0].folder = Some(r"D:\Zips".into());
        let rows: Vec<CategoryRow> = settings.categories.iter().take(2).map(|category| category_row(category, &settings)).collect();
        assert_eq!((rows[0].folder.as_str(), rows[0].own_folder), (r"D:\Zips", true));
        assert_eq!((rows[1].folder.as_str(), rows[1].own_folder), (r"C:\Down\Documents", false));
    }
}
