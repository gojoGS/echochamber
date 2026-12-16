use opencode_sdk::{OpencodeClient, SessionQuery};

fn service_password() -> String {
    std::env::var("OPENCODE_SERVER_PASSWORD")
        .ok()
        .or_else(opencode_sdk::local_service_password)
        .expect("OPENCODE_SERVER_PASSWORD is not set and opencode/service.json has no password")
}

fn foo() {
    let password = service_password();
    let client = OpencodeClient::new_with_password("127.0.0.1", 4096, &password);

    let info = client.server_info();
    if let Err(e) = info {
        panic!("could not reach the server: {e}")
    }

    let info = info.unwrap();
    println!(
        "connected to opencode {} at {}",
        info.version,
        info.urls.join(", ")
    );

    let projects = client.project_list().unwrap();
    for project in projects {
        let name = project
            .name
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("unnamed project in {}", project.canonical));
        println!("{name}");
        let worktrees = client.worktree_list(&project.id, false).unwrap();

        println!("\t{}", project.canonical);
        for session in client
            .session_list_all(&SessionQuery {
                directory: Some(project.canonical.clone()),
                ..Default::default()
            })
            .unwrap()
        {
            println!("\t\t{}", session.title.unwrap_or(session.id))
        }
        for worktree in worktrees {
            println!("\t{}", worktree.directory);
            let query = SessionQuery {
                directory: Some(worktree.directory.clone()),
                ..Default::default()
            };
            for session in client.session_list_all(&query).unwrap() {
                println!("\t\t{}", session.title.unwrap_or(session.id))
            }
        }
    }
}

fn count_unviewed(client: &mut OpencodeClient) {
    let sessions = client.session_list_all(&SessionQuery::default()).unwrap();
    let unviewed = sessions
        .iter()
        .filter(|sess| {
            sess.time.idle.is_some_and(|t_idle| {
                sess.time.viewed.is_none()
                    || sess.time.viewed.is_some_and(|t_viewed| t_viewed < t_idle)
            })
        })
        .count();

    println!("unread: {}", unviewed);
}

fn count_active(client: &mut OpencodeClient) {
    let active = client.session_active().iter().count();
    println!("active: {}", active)
}

fn main() {
    let password = service_password();
    let mut client = OpencodeClient::new_with_password("127.0.0.1", 4096, &password);
    count_unviewed(&mut client);
    count_active(&mut client);
}
