use opencode_sdk::OpencodeClient;

fn main() {
    let client = OpencodeClient::new_with_password(
        "127.0.0.1",
        4096,
        "REDACTED",
    );

    let info = client.get_info();
    if let Err(e) = info {
        panic!("could not reach the server: {e}")
    }

    let info = info.unwrap();
    println!(
        "connected to opencode {} at {}",
        info.version,
        info.urls.join(", ")
    );

    let projects = client.get_projects().unwrap();
    for project in projects {
        let name = project
            .name
            .as_deref()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("unnamed project in {}", project.canonical));
        println!("{} -> {name}", project.id);
        let worktrees = client.get_worktrees(&project, true).unwrap();
        for worktree in worktrees {
            println!("\t{}", worktree.directory);
        }
    }
}
