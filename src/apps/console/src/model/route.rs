//! The screens a person can go to.

use canaveral_sdk::types::Id;

/// One screen. A route that shows a single thing carries its identifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Route {
    Connection,
    Account,
    Installation,
    Organisations,
    /// One organisation, below [`Route::Organisations`].
    Organisation(Id),
    Nodes,
    /// One node, below [`Route::Nodes`].
    Node(Id),
    /// Where a request would be placed, below [`Route::Nodes`].
    Placement,
    Projects,
    /// One project: its organisation and itself, below [`Route::Projects`].
    Project(Id, Id),
    VirtualMachines,
    /// One virtual machine: its organisation, its project and itself, below
    /// [`Route::VirtualMachines`].
    Vm(Id, Id, Id),
    Queue,
    /// One ephemeral request: its organisation, its project and itself,
    /// below [`Route::Queue`].
    Ephemeral(Id, Id, Id),
    Routes,
    /// One route: its organisation, its project and itself, below
    /// [`Route::Routes`].
    RouteDetail(Id, Id, Id),
    /// The managed databases of a project.
    Databases,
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
    Section {
        title: "Storage",
        routes: &[Route::Databases],
    },
];

impl Route {
    /// Every top-level screen, in navigation order. A screen that shows one
    /// thing is reached from its parent.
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
            Route::Organisation(_) => "Organisation",
            Route::Nodes => "Nodes",
            Route::Node(_) => "Node",
            Route::Placement => "Placement",
            Route::Projects => "Projects",
            Route::Project(..) => "Project",
            Route::VirtualMachines => "Virtual machines",
            Route::Vm(..) => "Virtual machine",
            Route::Queue => "Queue",
            Route::Ephemeral(..) => "Ephemeral request",
            Route::Routes => "Routes",
            Route::RouteDetail(..) => "Route",
            Route::Databases => "Databases",
        }
    }

    /// The top-level screen that the navigation highlights for this one.
    pub fn parent(self) -> Route {
        match self {
            Route::Organisation(_) => Route::Organisations,
            Route::Node(_) | Route::Placement => Route::Nodes,
            Route::Project(..) => Route::Projects,
            Route::Vm(..) => Route::VirtualMachines,
            Route::Ephemeral(..) => Route::Queue,
            Route::RouteDetail(..) => Route::Routes,
            route => route,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LAB: &str = "7e000000-0000-4000-8000-000000000001";
    const PROJECT: &str = "9b000000-0000-4000-8000-000000000001";
    const THING: &str = "5c000000-0000-4000-8000-000000000001";

    /// A virtual machine, an ephemeral request and a route of one project.
    fn details() -> [Route; 3] {
        let (lab, project, thing) = (
            LAB.parse().unwrap(),
            PROJECT.parse().unwrap(),
            THING.parse().unwrap(),
        );
        [
            Route::Vm(lab, project, thing),
            Route::Ephemeral(lab, project, thing),
            Route::RouteDetail(lab, project, thing),
        ]
    }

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
        titles.push(Route::Organisation(LAB.parse().unwrap()).title());
        titles.push(Route::Node(LAB.parse().unwrap()).title());
        titles.push(Route::Placement.title());
        titles.push(Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap()).title());
        for detail in details() {
            titles.push(detail.title());
        }
        titles.sort_unstable();
        titles.dedup();
        assert_eq!(titles.len(), Route::all().count() + 7);
    }

    #[test]
    fn a_detail_screen_belongs_to_its_list() {
        let lab = Route::Organisation(LAB.parse().unwrap());
        assert_eq!(lab.parent(), Route::Organisations);
        assert!(!Route::all().any(|route| route == lab));
        for route in Route::all() {
            assert_eq!(route.parent(), route);
        }
        for detail in [Route::Node(LAB.parse().unwrap()), Route::Placement] {
            assert_eq!(detail.parent(), Route::Nodes);
            assert!(!Route::all().any(|route| route == detail));
        }
        // Two organisations are two screens.
        let other = Route::Organisation("7e000000-0000-4000-8000-000000000002".parse().unwrap());
        assert_ne!(lab, other);

        let project = Route::Project(LAB.parse().unwrap(), PROJECT.parse().unwrap());
        assert_eq!(project.parent(), Route::Projects);
        assert!(!Route::all().any(|route| route == project));

        let parents = [Route::VirtualMachines, Route::Queue, Route::Routes];
        for (detail, parent) in details().into_iter().zip(parents) {
            assert_eq!(detail.parent(), parent);
            assert!(!Route::all().any(|route| route == detail));
        }
    }
}
