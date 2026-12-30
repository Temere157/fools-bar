//! Agent templates: read from their files for each reply, listed in the catalogue for clients, and chosen by sessions.

mod common;

use std::path::{Path, PathBuf};

use common::llama::{FakeLlama, Step};
use common::{Client, TestServer};
use fools_bar_protocol::schema::{AgentInfo, Author, Instance};
use fools_bar_server::{ModelRef, OpenAi, ProviderEntry, Providers};

/// The fake as provider `llama`, taking any model, with `qwen` the default.
fn providers(llama: &FakeLlama) -> Providers {
    let entry = ProviderEntry {
        provider: Box::new(OpenAi::new(&llama.url, None, true).unwrap()),
        models: None,
        slots: None,
        context: None,
    };
    let default = ModelRef {
        provider: "llama".to_owned(),
        model: "qwen".to_owned(),
    };
    Providers::new([("llama".to_owned(), entry)], default).unwrap()
}

/// An agents directory in `dir` holding `files`, each as `(name, text)`.
fn agents(dir: &Path, files: &[(&str, &str)]) -> PathBuf {
    let agents = dir.join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    for (name, text) in files {
        std::fs::write(agents.join(name), text).unwrap();
    }
    agents
}

/// The system prompt of each request.
fn system_prompts(llama: &FakeLlama) -> Vec<String> {
    llama
        .requests()
        .into_iter()
        .map(|r| {
            let first = &r.body["messages"][0];
            assert_eq!(first["role"], "system");
            first["content"].as_str().unwrap().to_owned()
        })
        .collect()
}

fn info(name: &str, display_name: Option<&str>, description: &str, model: &str) -> AgentInfo {
    AgentInfo {
        name: name.to_owned(),
        display_name: display_name.map(str::to_owned),
        description: description.to_owned(),
        provider: "llama".to_owned(),
        model: model.to_owned(),
    }
}

#[tokio::test(start_paused = true)]
async fn replies_with_the_default_template() {
    let llama = FakeLlama::start([Step::Reply(&["hello"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let agents = agents(
        dir.path(),
        &[(
            "default.md",
            "---\nmodel:\n  provider: llama\n  model: coder\n---\n\nBe brief.\n",
        )],
    );
    let server = TestServer::with_agents(dir.path(), providers(&llama), Some(agents));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    client.wait_idle(&session).await;
    server.stop().await;

    let requests = llama.requests();
    assert_eq!(requests[0].body["model"], "coder");
    let system = &system_prompts(&llama)[0];
    assert!(
        system.starts_with("You are the agent `default`"),
        "{system}"
    );
    assert!(system.ends_with("\n\nBe brief."), "{system}");
    // The preamble says how far to trust each kind of author.
    for author in ["from=\"user\"", "from=\"system\"", "from=\"agent\""] {
        assert!(system.contains(author), "{system}");
    }
    let reply = &client.session(&session).messages[1];
    assert_eq!(reply.metadata.template.as_deref(), Some("default"));
    assert_eq!(reply.metadata.model.as_deref(), Some("coder"));
}

#[tokio::test(start_paused = true)]
async fn replies_as_the_session_s_agent() {
    let llama = FakeLlama::start([Step::Reply(&["looks good"])]).await;
    let dir = tempfile::tempdir().unwrap();
    // Without front matter, it's all instructions, and uses the default model.
    let agents = agents(dir.path(), &[("reviewer.md", "Look for bugs.\n")]);
    let server = TestServer::with_agents(dir.path(), providers(&llama), Some(agents));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "review").await;
    let reviewer = Instance {
        id: "reviewer".to_owned(),
        template: "reviewer".to_owned(),
    };
    client.set_agents(&session, &[reviewer]).await;
    client.post(&session, "m1", "check this").await;
    client.wait_idle(&session).await;
    server.stop().await;

    assert_eq!(llama.requests()[0].body["model"], "qwen");
    let system = &system_prompts(&llama)[0];
    assert!(
        system.starts_with("You are the agent `reviewer`"),
        "{system}"
    );
    assert!(system.ends_with("\n\nLook for bugs."), "{system}");
    let reply = &client.session(&session).messages[1];
    assert_eq!(reply.author, Author::Agent("reviewer".to_owned()));
    assert_eq!(reply.metadata.template.as_deref(), Some("reviewer"));
}

#[tokio::test(start_paused = true)]
async fn rereads_a_template_for_each_reply() {
    let llama = FakeLlama::start([Step::Reply(&["one"]), Step::Reply(&["two"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let agents = agents(dir.path(), &[("default.md", "First.\n")]);
    let server = TestServer::with_agents(dir.path(), providers(&llama), Some(agents.clone()));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    client.post(&session, "m1", "hi").await;
    client.wait_idle(&session).await;
    std::fs::write(agents.join("default.md"), "Second.\n").unwrap();
    client.post(&session, "m2", "again").await;
    client
        .wait_session(&session, |s| (s.messages.len() == 4).then_some(()))
        .await;
    client.wait_idle(&session).await;
    server.stop().await;

    let prompts = system_prompts(&llama);
    assert!(prompts[0].ends_with("\n\nFirst."), "{}", prompts[0]);
    assert!(prompts[1].ends_with("\n\nSecond."), "{}", prompts[1]);
}

#[tokio::test(start_paused = true)]
async fn lists_the_templates_that_check_out() {
    let llama = FakeLlama::start([]).await;
    let dir = tempfile::tempdir().unwrap();
    let agents = agents(
        dir.path(),
        &[
            (
                "reviewer.md",
                "---\ndisplay_name: Reviewer\ndescription: Reviews changes.\nmodel:\n  provider: llama\n  model: coder\n---\nLook for bugs.\n",
            ),
            ("misspelt.md", "---\ndescripton: typo\n---\n"),
            (
                "elsewhere.md",
                "---\nmodel:\n  provider: openai\n  model: gpt\n---\n",
            ),
            ("notes.txt", "not a template"),
        ],
    );
    let server = TestServer::with_agents(dir.path(), providers(&llama), Some(agents.clone()));
    let mut client = Client::connect(&server.socket).await;

    // Without a file of its own, the default is still offered, with the default model.
    let expected = [
        info("default", None, "", "qwen"),
        info("reviewer", Some("Reviewer"), "Reviews changes.", "coder"),
    ];
    client
        .wait_catalogue(|c| (c.agents == expected).then_some(()))
        .await;

    // Templates added later are listed once the server notices.
    std::fs::write(agents.join("writer.md"), "---\ndescription: Writes.\n---\n").unwrap();
    let expected = [
        info("default", None, "", "qwen"),
        info("reviewer", Some("Reviewer"), "Reviews changes.", "coder"),
        info("writer", None, "Writes.", "qwen"),
    ];
    client
        .wait_catalogue(|c| (c.agents == expected).then_some(()))
        .await;
    server.stop().await;
}

#[tokio::test(start_paused = true)]
async fn waits_for_a_missing_template() {
    let llama = FakeLlama::start([Step::Reply(&["here now"])]).await;
    let dir = tempfile::tempdir().unwrap();
    let agents = agents(dir.path(), &[]);
    let server = TestServer::with_agents(dir.path(), providers(&llama), Some(agents.clone()));
    let mut client = Client::connect(&server.socket).await;

    let session = client.create_session(1, "first").await;
    let writer = Instance {
        id: "writer".to_owned(),
        template: "writer".to_owned(),
    };
    client.set_agents(&session, &[writer]).await;
    client.post(&session, "m1", "hi").await;
    tokio::time::sleep(std::time::Duration::from_secs(10)).await;
    client.flush().await;
    assert!(llama.requests().is_empty());

    // Once its template appears, the agent replies.
    std::fs::write(agents.join("writer.md"), "Write.\n").unwrap();
    client.wait_idle(&session).await;
    server.stop().await;
    assert_eq!(llama.requests().len(), 1);
}
