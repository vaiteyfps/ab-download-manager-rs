//! The page with the queues, and when each of them starts and stops by itself.

use super::super::generated::{Glyph, Queues};
use super::super::message::{self, Question};
use super::super::{spawn, text};
use super::Main;
use super::models::update;
use crate::app::app;
use crate::ui::generated::QueueRow;
use abdm_core::{MAIN_QUEUE_ID, Queue, QueueId, Schedule as Plan, Weekdays};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::cell::Cell;
use std::rc::Rc;

const BAD_TIME: &str = "This is not a time. Write it like 09:30.";

/// What the page shows.
#[derive(Default)]
pub(super) struct Schedule {
    current: Cell<QueueId>,
    rows: Rc<VecModel<QueueRow>>,
    /// The days of the current queue, Monday first.
    days: Rc<VecModel<bool>>,
}

impl Main {
    pub(super) fn connect_schedule(self: &Rc<Self>) {
        let queues = self.window.global::<Queues>();
        queues.set_rows(ModelRc::from(Rc::clone(&self.schedule.rows) as Rc<dyn Model<Data = QueueRow>>));
        queues.set_days(ModelRc::from(Rc::clone(&self.schedule.days) as Rc<dyn Model<Data = bool>>));
        queues.on_choose(self.handler_with(|main, row: i32| {
            if let Some((queue, _)) = main.queue_at(row) {
                main.choose_queue(queue);
            }
        }));
        queues.on_add(self.handler(Self::add_queue));
        queues.on_delete(self.handler(Self::delete_queue));
        queues.on_start(self.handler(|main| main.change_queue(|queue| app().manager.start_queue(queue.id))));
        queues.on_stop(self.handler(|main| main.change_queue(|queue| app().manager.stop_queue(queue.id))));
        queues.on_rename(self.handler_with(|main, name: SharedString| {
            main.change_queue(|queue| app().manager.update_queue(queue.id, &name, queue.max_concurrent));
        }));
        queues.on_set_at_once(self.handler_with(|main, count: i32| {
            main.change_queue(|queue| app().manager.update_queue(queue.id, &queue.name, u32::try_from(count).unwrap_or(1)));
        }));
        queues.on_set_starts(self.handler_with(|main, on: bool| main.change_plan(|plan| plan.start_enabled = on)));
        queues.on_set_stops(self.handler_with(|main, on: bool| main.change_plan(|plan| plan.stop_enabled = on)));
        queues.on_set_start_time(self.handler_with(|main, time: SharedString| {
            main.change_time(&time, |plan, minute| plan.start_minute = minute);
        }));
        queues.on_set_stop_time(self.handler_with(|main, time: SharedString| {
            main.change_time(&time, |plan, minute| plan.stop_minute = minute);
        }));
        queues.on_toggle_day(self.handler_with(|main, day: i32| {
            let Some(queue) = main.queue() else { return };
            let days = toggled(queue.schedule.days, day);
            if days.is_empty() {
                main.queue_problem("At least one day is needed.");
            } else {
                main.change_plan(|plan| plan.days = days);
            }
        }));
    }

    pub(super) fn show_schedule(&self) {
        let Some(current) = self.queue() else { return };
        self.schedule.current.set(current.id);
        let list = self.list.borrow();
        let rows = list.queues().iter().map(|queue| QueueRow {
            name: queue.name.as_str().into(),
            files: text::count(queue.items.len(), "file").into(),
            plan: plan_in_words(&queue.schedule).into(),
            running: queue.active,
            selected: queue.id == current.id,
        });
        update(&self.schedule.rows, rows.collect());
        update(&self.schedule.days, (0..7).map(|day| current.schedule.days.contains(day)).collect());
        let queues = self.window.global::<Queues>();
        queues.set_name(current.name.as_str().into());
        queues.set_is_main(current.id == MAIN_QUEUE_ID);
        queues.set_running(current.active);
        queues.set_at_once(i32::try_from(current.max_concurrent).unwrap_or(1));
        queues.set_starts(current.schedule.start_enabled);
        queues.set_start_time(text::time(current.schedule.start_minute).into());
        queues.set_stops(current.schedule.stop_enabled);
        queues.set_stop_time(text::time(current.schedule.stop_minute).into());
    }

    /// The queue that is shown. If it is gone, the first one.
    fn queue(&self) -> Option<Queue> {
        let list = self.list.borrow();
        let current = self.schedule.current.get();
        list.queues().iter().find(|queue| queue.id == current).or_else(|| list.queues().first()).cloned()
    }

    fn choose_queue(&self, queue: QueueId) {
        self.schedule.current.set(queue);
        self.queue_problem("");
        self.show_schedule();
    }

    fn queue_problem(&self, problem: &str) {
        self.window.global::<Queues>().set_problem(problem.into());
    }

    /// Change the queue that is shown, and show it at once.
    fn change_queue(&self, change: impl FnOnce(&Queue) -> abdm_core::Result<()>) {
        let Some(queue) = self.queue() else { return };
        let result = change(&queue);
        self.queue_problem(&result.err().map_or_default(|e| e.to_string()));
        self.list.borrow_mut().queues_changed(app().manager.queues());
        self.show_schedule();
    }

    fn change_plan(&self, change: impl FnOnce(&mut Plan)) {
        self.change_queue(|queue| {
            let mut plan = queue.schedule.clone();
            change(&mut plan);
            app().manager.set_queue_schedule(queue.id, plan)
        });
    }

    fn change_time(&self, time: &str, change: impl FnOnce(&mut Plan, u32)) {
        match text::parse_time(time) {
            Some(minute) => self.change_plan(|plan| change(plan, minute)),
            None => self.queue_problem(BAD_TIME),
        }
    }

    fn add_queue(self: &Rc<Self>) {
        let names: Vec<String> = self.list.borrow().queues().iter().map(|queue| queue.name.clone()).collect();
        match app().manager.create_queue(&free_name(&names), 1) {
            Ok(queue) => {
                self.list.borrow_mut().queues_changed(app().manager.queues());
                self.choose_queue(queue);
            }
            Err(e) => self.queue_problem(&e.to_string()),
        }
    }

    fn delete_queue(self: &Rc<Self>) {
        let Some(queue) = self.queue() else { return };
        let main = Rc::downgrade(self);
        spawn(async move {
            let question = Question {
                glyph: Glyph::Trash,
                title: format!("Delete the queue \"{}\"?", text::middle(&queue.name, 40)),
                text: "Its downloads stay, and go to the main queue.".into(),
                yes: "Delete".into(),
                no: "Cancel".into(),
                danger: true,
                ..Question::default()
            };
            if message::ask(question).await.is_some()
                && let Some(main) = main.upgrade()
            {
                main.change_queue(|_| app().manager.delete_queue(queue.id));
            }
        });
    }
}

/// The same days with one more, or one less.
pub(super) fn toggled(days: Weekdays, day: i32) -> Weekdays {
    let day = u8::try_from(day).unwrap_or(u8::MAX);
    (0..7).filter(|other| days.contains(*other) != (*other == day)).collect()
}

/// "Queue 2", or the next number that is free.
fn free_name(names: &[String]) -> String {
    let mut candidates = (names.len() + 1..).map(|number| format!("Queue {number}"));
    candidates.find(|name| !names.contains(name)).unwrap_or_default()
}

fn plan_in_words(plan: &Plan) -> String {
    let (start, stop) = (text::time(plan.start_minute), text::time(plan.stop_minute));
    let times = match (plan.start_enabled, plan.stop_enabled) {
        (false, false) => return "by hand".into(),
        (true, true) => format!("{start} to {stop}"),
        (true, false) => format!("from {start}"),
        (false, true) => format!("until {stop}"),
    };
    format!("{}, {times}", days_in_words(plan.days))
}

fn days_in_words(days: Weekdays) -> String {
    const NAMES: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
    let chosen: Vec<usize> = days.iter().map(usize::from).collect();
    match chosen.as_slice() {
        [_, _, _, _, _, _, _] => "every day".into(),
        [0, 1, 2, 3, 4] => "weekdays".into(),
        [5, 6] => "weekends".into(),
        some => some.iter().filter_map(|day| NAMES.get(*day)).copied().collect::<Vec<_>>().join(" "),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_in_words() {
        let plan = |start_enabled, stop_enabled, days: &[u8]| {
            plan_in_words(&Plan { start_enabled, stop_enabled, days: days.iter().copied().collect(), ..Plan::default() })
        };
        assert_eq!(plan(false, false, &[1]), "by hand");
        assert_eq!(plan(true, true, &[0, 1, 2, 3, 4]), "weekdays, 02:30 to 07:30");
        assert_eq!(plan(true, false, &[5, 6]), "weekends, from 02:30");
        assert_eq!(plan(false, true, &[0, 1, 2, 3, 4, 5, 6]), "every day, until 07:30");
        assert_eq!(plan(true, false, &[2, 6]), "Wed Sun, from 02:30");
    }

    #[test]
    fn days_are_turned_on_and_off() {
        let days: Weekdays = [0, 3].into_iter().collect();
        assert_eq!(toggled(days, 3), [0].into_iter().collect());
        assert_eq!(toggled(days, 6), [0, 3, 6].into_iter().collect());
        assert_eq!(toggled(days, 9), days);
    }

    #[test]
    fn new_queues_get_a_free_name() {
        assert_eq!(free_name(&["Main".into()]), "Queue 2");
        assert_eq!(free_name(&["Main".into(), "Queue 3".into()]), "Queue 4");
    }
}
