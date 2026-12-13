//! Render the database plan for the disposable Canaveral OS lab.
//! A matching executor configuration supplies the disk before task startup.
use canaveral_domain::{PermanentConfig, PermanentSpec, PostgresPlan, ProjectScope};
use uuid::Uuid;

fn main() {
    let ids: Vec<Uuid> = std::env::args()
        .skip(1)
        .map(|arg| arg.parse().expect("expected UUID"))
        .collect();
    let [organisation_id, project_id, image, volume] = ids[..] else {
        panic!("expected organisation, project, image and disk UUIDs");
    };
    let project = ProjectScope {
        organisation_id,
        project_id,
    };
    let plan = PostgresPlan::new(project, image, volume, 128).expect("invalid database plan");
    println!(
        "{}",
        serde_json::to_string(&PermanentSpec {
            schema_version: 1,
            name: "postgres".into(),
            workload: PermanentConfig::Service(plan.service),
        })
        .unwrap()
    );
}
