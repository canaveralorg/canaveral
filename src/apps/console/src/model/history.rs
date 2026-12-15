//! Where a person has been, so Back and Forward return there.

use super::route::Route;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    entries: Vec<Route>,
    current: usize,
}

impl History {
    pub fn new(start: Route) -> Self {
        Self {
            entries: vec![start],
            current: 0,
        }
    }

    pub fn current(&self) -> Route {
        self.entries[self.current]
    }

    /// Goes to a screen and drops what was ahead. Returns whether the screen
    /// changed: going to the current one adds nothing.
    pub fn visit(&mut self, route: Route) -> bool {
        if route == self.current() {
            return false;
        }
        self.entries.truncate(self.current + 1);
        self.entries.push(route);
        self.current += 1;
        true
    }

    pub fn can_go_back(&self) -> bool {
        self.current > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.current + 1 < self.entries.len()
    }

    pub fn back(&mut self) -> bool {
        let possible = self.can_go_back();
        if possible {
            self.current -= 1;
        }
        possible
    }

    pub fn forward(&mut self) -> bool {
        let possible = self.can_go_forward();
        if possible {
            self.current += 1;
        }
        possible
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starts_with_nowhere_to_go() {
        let mut history = History::new(Route::Connection);
        assert!(!history.back());
        assert!(!history.forward());
        assert_eq!(history.current(), Route::Connection);
    }

    #[test]
    fn back_and_forward_retrace_the_visits() {
        let mut history = History::new(Route::Connection);
        assert!(history.visit(Route::Nodes));
        assert!(history.visit(Route::Queue));

        assert!(history.back());
        assert_eq!(history.current(), Route::Nodes);
        assert!(history.back());
        assert_eq!(history.current(), Route::Connection);
        assert!(!history.can_go_back());

        assert!(history.forward());
        assert!(history.forward());
        assert_eq!(history.current(), Route::Queue);
        assert!(!history.can_go_forward());
    }

    #[test]
    fn a_new_visit_drops_what_was_ahead() {
        let mut history = History::new(Route::Connection);
        history.visit(Route::Nodes);
        history.visit(Route::Queue);
        history.back();

        assert!(history.visit(Route::Projects));
        assert!(!history.can_go_forward());
        history.back();
        assert_eq!(history.current(), Route::Nodes);
    }

    #[test]
    fn visiting_the_current_screen_changes_nothing() {
        let mut history = History::new(Route::Connection);
        history.visit(Route::Nodes);
        history.back();

        let before = history.clone();
        assert!(!history.visit(Route::Connection));
        assert_eq!(history, before, "what was ahead is still there");
    }

    #[test]
    fn detail_screens_are_retraced_too() {
        let lab = Route::Organisation("7e000000-0000-4000-8000-000000000001".parse().unwrap());
        let works = Route::Organisation("7e000000-0000-4000-8000-000000000002".parse().unwrap());
        let mut history = History::new(Route::Organisations);
        assert!(history.visit(lab));
        assert!(history.visit(works));
        assert!(!history.visit(works));
        assert!(history.back());
        assert_eq!(history.current(), lab);
        assert!(history.back());
        assert_eq!(history.current(), Route::Organisations);
        assert!(history.forward());
        assert_eq!(history.current(), lab);
    }
}
