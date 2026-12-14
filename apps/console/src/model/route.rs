//! The screens a person can go to.

/// One screen. A route that shows a single thing will carry its identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Connection,
    Account,
    Installation,
    Organisations,
    Nodes,
    Projects,
    VirtualMachines,
    Queue,
    Routes,
}

/// A named group of screens in the navigation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Section {
    pub title: &'static str,
    pub routes: &'static [Route],
}

/// The navigation, in the order it is shown, read and stepped through.
pub const SECTIONS: &[Section] = &[
    Section {
        title: "You",
        routes: &[Route::Connection, Route::Account],
    },
    Section {
        title: "Cluster",
        routes: &[Route::Installation, Route::Organisations, Route::Nodes],
    },
    Section {
        title: "Workloads",
        routes: &[
            Route::Projects,
            Route::VirtualMachines,
            Route::Queue,
            Route::Routes,
        ],
    },
];

impl Route {
    /// Every screen, in navigation order.
    pub fn all() -> impl Iterator<Item = Route> {
        SECTIONS.iter().flat_map(|section| section.routes).copied()
    }

    /// The name of the screen, the same wherever it appears.
    pub fn title(self) -> &'static str {
        match self {
            Route::Connection => "Connection",
            Route::Account => "Account",
            Route::Installation => "Installation",
            Route::Organisations => "Organisations",
            Route::Nodes => "Nodes",
            Route::Projects => "Projects",
            Route::VirtualMachines => "Virtual machines",
            Route::Queue => "Queue",
            Route::Routes => "Routes",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_navigation_lists_no_screen_twice() {
        let routes: Vec<_> = Route::all().collect();
        for (index, route) in routes.iter().enumerate() {
            assert!(
                !routes[..index].contains(route),
                "{route:?} is listed twice"
            );
        }
    }

    #[test]
    fn every_screen_has_its_own_name() {
        let mut titles: Vec<_> = Route::all().map(Route::title).collect();
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), Route::all().count());
    }
}
