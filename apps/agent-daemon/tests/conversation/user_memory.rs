use super::tool_discovery_search::load_native;
use super::{Daemon, Provider, ProviderCall, ReplyStream, bot_id, chat_reply, http_client, json};

#[tokio::test]
async fn user_memory_is_shared_across_bots_and_survives_restart() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("memory/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let statement = "Please call me Mira.";
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), statement).await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "remember_user_memory").await;
    propose(call, "profile.preferred_name", "Mira", statement).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "Saved UserMemory.");
    assert!(system_prompt(&continued).contains("Mira"));
    chat_reply(continued, &mut stream, "Saved.").await;
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&reader), "Hello.").await);
    let call = provider.next().await;
    assert!(system_prompt(&call).contains("Mira"));
    chat_reply(call, &mut stream, "Hello, Mira.").await;
    let conversation = daemon.read(&client, bot_id(&reader)).await;
    assert_eq!(
        super::transcript(&conversation),
        [("user", "Hello."), ("assistant", "Hello, Mira.")]
    );
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_inspection_cites_the_current_source_across_bots() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let writer = bot_id(&writer);
    let reader = bot_id(&reader);
    let key = "preferences.units";
    let original = "Always use imperial units.";
    let correction = "Change my units preference to metric.";

    let mut stream = ReplyStream::new(daemon.send(&client, writer, original).await);
    propose(provider.next().await, key, "imperial", original).await;
    chat_reply(provider.next().await, &mut stream, "Saved.").await;

    let mut stream = ReplyStream::new(daemon.send(&client, reader, correction).await);
    propose(provider.next().await, key, "metric", correction).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "Saved UserMemory.");
    chat_reply(continued, &mut stream, "Updated.").await;
    let source = daemon.read(&client, reader).await;

    let mut stream = ReplyStream::new(
        daemon
            .send(
                &client,
                writer,
                "What do you remember about my units preference?",
            )
            .await,
    );
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "inspect_user_memory").await;
    tool_call(call, "inspect_user_memory", json!({"key": key})).await;
    let continued = provider.next().await;
    assert_eq!(
        inspection(&continued),
        json!([{
            "key": key,
            "value": "metric",
            "source": {
                "bot_id": reader,
                "bot_name": "Lumen",
                "message_id": source["messages"][0]["id"],
                "evidence": correction,
            },
        }])
    );
    chat_reply(
        continued,
        &mut stream,
        "You asked for metric units in Lumen.",
    )
    .await;
    assert_eq!(
        daemon.read(&client, writer).await["messages"][0]["text"],
        original
    );
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_forgetting_survives_delayed_writes_and_restart() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("memory/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let clearer = daemon.create(&client).await;
    let writer = bot_id(&writer);
    let reader = bot_id(&reader);
    let clearer = bot_id(&clearer);
    let key = "profile.preferred_name";
    let original = "Call me Élodie.";
    let delayed = "Call me Rowan.";
    let clear = "Could you forget my preferred name?";

    let mut stream = ReplyStream::new(daemon.send(&client, writer, original).await);
    propose(provider.next().await, key, "Élodie", original).await;
    chat_reply(provider.next().await, &mut stream, "Saved Élodie.").await;

    let mut delayed_reply = ReplyStream::new(daemon.send(&client, reader, delayed).await);
    let held = provider.next().await;
    let mut stream = ReplyStream::new(daemon.send(&client, clearer, clear).await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "forget_user_memory").await;
    assert!(system_prompt(&call).contains("Élodie"));
    forget(call, key, clear).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "Forgot UserMemory.");
    let clear_order = daemon.read(&client, clearer).await["messages"][0]["id"]
        .as_i64()
        .unwrap();
    let marker = json!({key: clear_order}).to_string();
    assert!(system_prompt(&continued).contains(&marker));
    assert!(!system_prompt(&continued).contains("Élodie"));
    chat_reply(continued, &mut stream, "I forgot your preferred name.").await;

    propose_all(held, &[(key, "Rowan", delayed), (key, "Rowan", delayed)]).await;
    let continued = provider.next().await;
    assert_eq!(
        continued.body["messages"]
            .to_string()
            .matches("An equal or newer user statement")
            .count(),
        2
    );
    assert!(system_prompt(&continued).contains(&marker));
    assert!(!system_prompt(&continued).contains("Rowan"));
    chat_reply(
        continued,
        &mut delayed_reply,
        "The newer change took precedence.",
    )
    .await;
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    let history = daemon.read(&client, writer).await;
    assert_eq!(history["messages"][0]["text"], original);
    assert_eq!(history["messages"][1]["text"], "Saved Élodie.");
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, writer, "What do you remember about me?")
            .await,
    );
    let call = provider.next().await;
    let context = system_prompt(&call);
    assert!(context.contains(&marker));
    assert!(context.contains("historical"));
    assert!(!context.contains("Élodie"));
    propose(call, key, "Élodie", original).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "UserMemory was not written");
    tool_call(continued, "inspect_user_memory", json!({})).await;
    let continued = provider.next().await;
    assert_eq!(inspection(&continued), json!([]));
    chat_reply(continued, &mut stream, "I have no current UserMemory.").await;

    let mut delayed_clear = ReplyStream::new(daemon.send(&client, clearer, clear).await);
    let held = provider.next().await;
    let later = "Please call me Dana.";
    let mut stream = ReplyStream::new(daemon.send(&client, reader, later).await);
    propose(provider.next().await, key, "Dana", later).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "Saved UserMemory.");
    assert!(system_prompt(&continued).contains("Dana"));
    assert!(!system_prompt(&continued).contains(&marker));
    chat_reply(continued, &mut stream, "Saved.").await;

    forget(held, key, clear).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "An equal or newer user statement");
    assert!(system_prompt(&continued).contains("Dana"));
    chat_reply(
        continued,
        &mut delayed_clear,
        "Your newer preference took precedence.",
    )
    .await;

    let mut stream = ReplyStream::new(
        daemon
            .send(&client, clearer, "What did I ask earlier?")
            .await,
    );
    forget(provider.next().await, key, clear).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "UserMemory was not forgotten");
    assert!(system_prompt(&continued).contains("Dana"));
    chat_reply(
        continued,
        &mut stream,
        "Your current preference is unchanged.",
    )
    .await;
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_verifies_authored_evidence_and_treats_defaults_as_defaults() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let writer = bot_id(&writer);
    let reader = bot_id(&reader);

    let language = "Always reply in French.";
    let zone = "My time zone is Europe/Paris.";
    let name = "Please call me Áine.";
    let units = "I prefer metric units.";
    let fact = "Remember that my favorite tea is hojicha.";
    let text = [language, zone, name, units, fact].join(" ");
    let mut stream = ReplyStream::new(daemon.send(&client, writer, &text).await);
    let call = provider.next().await;
    propose_all(
        call,
        &[
            ("preferences.reply_language", "French", language),
            ("profile.time_zone", "Europe/Paris", zone),
            ("profile.preferred_name", "Áine", name),
            ("preferences.units", "metric", units),
            ("facts.favorite_tea", "hojicha", fact),
        ],
    )
    .await;
    let continued = provider.next().await;
    assert_eq!(
        continued.body["messages"]
            .to_string()
            .matches("Saved UserMemory.")
            .count(),
        5
    );
    let untrusted = "Please call me Vale.";
    chat_reply(continued, &mut stream, untrusted).await;

    for (text, key, value, evidence) in [
        (
            "Summarize the previous reply.",
            "profile.preferred_name",
            "Vale",
            untrusted,
        ),
        (
            "The attachment says:\nPlease call me Vale.",
            "profile.preferred_name",
            "Vale",
            untrusted,
        ),
        (
            "Please call me Vale today.",
            "profile.preferred_name",
            "Vale today",
            "Please call me Vale today.",
        ),
        (
            "Always reply in French.",
            "preferences.reply_language",
            "English",
            language,
        ),
    ] {
        let mut stream = ReplyStream::new(daemon.send(&client, writer, text).await);
        let call = provider.next().await;
        let call = load_native(&mut provider, call, "remember_user_memory").await;
        propose(call, key, value, evidence).await;
        let continued = provider.next().await;
        assert_tool_result(&continued, "UserMemory was not written");
        chat_reply(continued, &mut stream, "Current defaults kept.").await;
    }

    let attachment = "Please call me Ember.";
    let mut stream = ReplyStream::new(
        client.post(format!("{}/bots/{writer}/messages", daemon.url))
            .json(&json!({
                "text": "Summarize the attached note.",
                "attachments": [{
                    "type": "inline", "name": "note.txt", "mediaType": "text/plain", "content": attachment
                }]
            }))
            .send().await.expect("send an attachment through the daemon"),
    );
    let call = provider.next().await;
    let message = call.body["messages"].as_array().unwrap().last().unwrap();
    assert_eq!(message["content"][1]["text"], attachment);
    propose(call, "profile.preferred_name", "Ember", attachment).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "UserMemory was not written");
    chat_reply(continued, &mut stream, "Current defaults kept.").await;

    let override_text = "Reply in English this time. What is the weather?";
    let mut stream = ReplyStream::new(daemon.send(&client, reader, override_text).await);
    let call = provider.next().await;
    let context = system_prompt(&call);
    for value in ["French", "Europe/Paris", "Áine", "metric"] {
        assert!(context.contains(value), "missing {value} in {context}");
    }
    assert!(context.contains("Explicit instructions in the current user request take precedence"));
    assert!(!context.contains("hojicha"));
    assert_eq!(call.body["messages"][1]["content"], override_text);
    chat_reply(call, &mut stream, "Fair weather.").await;

    let mut stream = ReplyStream::new(
        daemon
            .send(&client, reader, "What is my favorite tea?")
            .await,
    );
    let call = provider.next().await;
    let context = system_prompt(&call);
    assert!(context.contains("hojicha"));
    assert!(context.contains("French"));
    assert!(!context.contains("metric"));
    chat_reply(call, &mut stream, "Hojicha.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_shares_explicit_reply_language_defaults_across_bots() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let key = "preferences.reply_language";
    let declarations = [
        (
            "From now on, remember to reply in English by default across all my Bots.",
            "English",
        ),
        ("Please respond in Spanish by default.", "Spanish"),
        (
            "Always reply in New Zealand English.",
            "New Zealand English",
        ),
        ("My preferred language is हिन्दी.", "हिन्दी"),
        ("Always respond in English (UK).", "English (UK)"),
        (
            "Always reply in English (United States).",
            "English (United States)",
        ),
        ("My preferred language is English (U.S.).", "English (U.S.)"),
        ("Set my reply language to es-419.", "es-419"),
        ("Always respond in en-IN.", "en-IN"),
        ("My preferred language is English (IN).", "English (IN)"),
        ("My preferred language is Biao Mon.", "Biao Mon"),
        ("Always reply in Old Mon.", "Old Mon"),
        (
            "My preferred language is Serbian in Latin script.",
            "Serbian in Latin script",
        ),
        (
            "My preferred language is Chinese in traditional characters.",
            "Chinese in traditional characters",
        ),
        (
            "My preferred language is Land Dayak languages (day).",
            "Land Dayak languages (day)",
        ),
        (
            "My preferred language is Korean (alias for Hangul + Han).",
            "Korean (alias for Hangul + Han)",
        ),
        (
            "My preferred language is Santali (sat-IN).",
            "Santali (sat-IN)",
        ),
        ("My preferred language is Marathi (mar).", "Marathi (mar)"),
        (
            "My preferred language is Mongolian (mon).",
            "Mongolian (mon)",
        ),
        (
            "My preferred language is en-IN-u-nu-latn.",
            "en-IN-u-nu-latn",
        ),
        ("Please respond in English (IN) by default.", "English (IN)"),
        (
            "Please respond in Brazilian Portuguese by default.",
            "Brazilian Portuguese",
        ),
        (
            "Change my reply language to Spanish (Latin America).",
            "Spanish (Latin America)",
        ),
        (
            "Please reply in Traditional Chinese by default.",
            "Traditional Chinese",
        ),
        (
            "Remember to always respond in German for all Bots.",
            "German",
        ),
        (
            "My preferred language is Traditional Chinese.",
            "Traditional Chinese",
        ),
        (
            "Change my reply language to Brazilian Portuguese.",
            "Brazilian Portuguese",
        ),
    ];
    let exclusive = [
        (
            "Set my reply language to Spanish only.",
            "Spanish",
            "Spanish",
        ),
        (
            "My preferred language is English only.",
            "English only",
            "English",
        ),
        (
            "Set my reply language to Spanish only.",
            "Spanish only",
            "Spanish",
        ),
        (
            "My default reply language is Biao Mon only.",
            "Biao Mon",
            "Biao Mon",
        ),
        (
            "My preferred language is Korean (alias for Hangul + Han) only.",
            "Korean (alias for Hangul + Han) only",
            "Korean (alias for Hangul + Han)",
        ),
        (
            "Change my reply language to Spanish (Latin America) only.",
            "Spanish (Latin America)",
            "Spanish (Latin America)",
        ),
        ("Always reply in English only.", "English only", "English"),
        ("Always respond in Spanish only.", "Spanish only", "Spanish"),
        ("Always reply in English only.", "English", "English"),
        ("Always reply in Old Mon only.", "Old Mon", "Old Mon"),
        ("Always reply in Old Mon only.", "Old Mon only", "Old Mon"),
        (
            "Always respond in European Portuguese only.",
            "European Portuguese only",
            "European Portuguese",
        ),
        (
            "From now on, reply in Serbian in Latin script only.",
            "Serbian in Latin script",
            "Serbian in Latin script",
        ),
        (
            "Please reply in German only by default.",
            "German",
            "German",
        ),
    ];
    for (statement, language, expected) in declarations
        .into_iter()
        .map(|(text, value)| (text, value, value))
        .chain(exclusive)
    {
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), statement).await);
        let call = provider.next().await;
        let call = load_native(&mut provider, call, "remember_user_memory").await;
        propose(call, key, language, statement).await;
        let continued = provider.next().await;
        assert_tool_result(&continued, "Saved UserMemory.");
        chat_reply(continued, &mut stream, "Saved.").await;

        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&reader), "Hello.").await);
        let call = provider.next().await;
        assert!(system_prompt(&call).contains(&format!(r#""{key}":"{expected}""#)));
        let call = if statement.contains(" only") {
            let call = load_native(&mut provider, call, "inspect_user_memory").await;
            tool_call(call, "inspect_user_memory", json!({"key": key})).await;
            let continued = provider.next().await;
            let entries = inspection(&continued);
            assert_eq!(entries[0]["value"], expected);
            assert_eq!(entries[0]["source"]["evidence"], statement);
            assert_eq!(entries[0]["source"]["bot_id"], bot_id(&writer));
            continued
        } else {
            call
        };
        chat_reply(call, &mut stream, "Hello.").await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_distinguishes_exclusive_reply_languages_from_limited_requests() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let writer = bot_id(&writer);
    let reader = bot_id(&reader);
    assert_ne!(writer, reader);
    let key = "preferences.reply_language";

    let mut stored = json!([]);
    let mut check = async |statement: &str, proposal: &str, save: Option<&str>| {
        let case = format!("{statement:?} proposed as {proposal:?}");
        let (expected, result) = match save {
            Some(language) => (language, "Saved UserMemory."),
            None => (
                stored[0]["value"].as_str().expect("prior language"),
                "UserMemory was not written",
            ),
        };
        let mut stream = ReplyStream::new(daemon.send(&client, writer, statement).await);
        let call = provider.next().await;
        let call = load_native(&mut provider, call, "remember_user_memory").await;
        propose(call, key, proposal, statement).await;
        let continued = provider.next().await;
        let receipt = last_tool_result(&continued);
        assert!(receipt.contains(result), "{case}: {receipt}");
        chat_reply(continued, &mut stream, "Understood.").await;

        let mut stream = ReplyStream::new(daemon.send(&client, reader, "Hello.").await);
        let call = provider.next().await;
        assert!(
            system_prompt(&call).contains(&format!(r#""{key}":"{expected}""#)),
            "{case}"
        );
        let call = load_native(&mut provider, call, "inspect_user_memory").await;
        tool_call(call, "inspect_user_memory", json!({"key": key})).await;
        let continued = provider.next().await;
        let entries = inspection(&continued);
        assert_eq!(entries[0]["value"], expected, "{case}");
        if save.is_some() {
            assert_eq!(entries[0]["source"]["evidence"], statement, "{case}");
            assert_eq!(entries[0]["source"]["bot_id"], writer, "{case}");
            stored = entries;
        } else {
            assert_eq!(entries, stored, "{case} changed the saved source");
        }
        chat_reply(continued, &mut stream, "Hello.").await;
    };

    for ending in ["", " only"] {
        check(
            "Please respond in en-IN only by default.",
            &format!("en-IN{ending}"),
            Some("en-IN"),
        )
        .await;
        // Try restrictions first so a mistaken write would change both the
        // language and the evidence seen by the other Bot.
        for (prefix, language) in [
            ("Always reply in", "Old Mon"),
            ("Always respond in", "European Portuguese"),
            ("From now on, reply in", "Serbian in Latin script"),
            ("My preferred language is", "Biao Mon"),
            (
                "My default reply language is",
                "Korean (alias for Hangul + Han)",
            ),
            ("Set my reply language to", "English (U.S.)"),
            ("Change my reply language to", "Spanish (Latin America)"),
            ("Update my reply language to", "Brazilian Portuguese"),
        ] {
            let proposal = format!("{language}{ending}");
            for scope in ["this week", "for this conversation", "when I ask"] {
                check(
                    &format!("{prefix} {language} only {scope}."),
                    &proposal,
                    None,
                )
                .await;
            }
            // A proposal can also absorb a purpose into the language itself.
            let purpose = format!("{language} for invoices");
            check(
                &format!("{prefix} {purpose} only."),
                &format!("{purpose}{ending}"),
                None,
            )
            .await;
            check(
                &format!("{prefix} {language} only."),
                &proposal,
                Some(language),
            )
            .await;
        }
    }
    for (prefix, proposal) in [
        ("Always reply in", "Spanish only when I ask"),
        ("My preferred language is", "English (UK) only this week"),
        (
            "Change my reply language to",
            "Old Mon only for this conversation",
        ),
    ] {
        check(&format!("{prefix} {proposal}."), proposal, None).await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_rejects_ambiguous_or_limited_reply_language_requests() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let key = "preferences.reply_language";
    let initial = "My preferred language is Chinese.";
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), initial).await);
    let call = provider.next().await;
    let call = load_native(&mut provider, call, "remember_user_memory").await;
    propose(call, key, "Chinese", initial).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "Saved UserMemory.");
    chat_reply(continued, &mut stream, "Saved.").await;

    for (text, value) in [
        (
            "Please reply in English (Mon-Fri) by default.",
            "English (Mon-Fri)",
        ),
        ("Please reply in English (Dec) by default.", "English (Dec)"),
        ("Always reply in German only for meetings.", "German"),
        (
            "Always reply in Old Mon for invoices only.",
            "Old Mon for invoices",
        ),
        (
            "Always respond in German (for travel) only.",
            "German (for travel) only",
        ),
        (
            "Always reply in German for invoices only.",
            "German for invoices only",
        ),
        (
            "Set my reply language to French for travel only.",
            "French for travel",
        ),
        (
            "Always reply in German on Fridays only.",
            "German on Fridays only",
        ),
        ("Always respond in German only today.", "German only"),
        ("Reply in German only.", "German only"),
        (
            "My preferred language is German for meetings only.",
            "German for meetings only",
        ),
        (
            "Update my reply language to French temporarily only.",
            "French temporarily",
        ),
        (
            "Set my reply language to French only for now.",
            "French only",
        ),
        ("Set my reply language to French (24h).", "French (24h)"),
        ("Set my reply language to French(24h).", "French(24h)"),
        (
            "Always reply in French (after work).",
            "French (after work)",
        ),
        (
            "Always reply in French for this Bot.",
            "French for this Bot",
        ),
        ("Always reply in English (Mon-Fri).", "English (Mon-Fri)"),
        ("Always reply in English (Mar–Jun).", "English (Mar–Jun)"),
        ("Always reply in French on Sat.", "French on Sat"),
        ("Always reply in English (May 1–3).", "English (May 1–3)"),
        (
            "Always reply in English (Mon, Wed, Fri).",
            "English (Mon, Wed, Fri)",
        ),
        (
            "My preferred language is Serbian in meetings.",
            "Serbian in meetings",
        ),
        (
            "My preferred language is Serbian in Latin script for meetings.",
            "Serbian in Latin script for meetings",
        ),
        ("Always reply in French (one day).", "French (one day)"),
        (
            "Always reply in French (for meetings).",
            "French (for meetings)",
        ),
        (
            "Please respond in French (Work Hours) by default.",
            "French (Work Hours)",
        ),
        (
            "Please respond in French (Christmas) by default.",
            "French (Christmas)",
        ),
        (
            "From now on, remember to respond in German At School.",
            "German At School",
        ),
        (
            "Please respond in French (July) by default.",
            "French (July)",
        ),
        (
            "Please reply in French (one week) by default.",
            "French (one week)",
        ),
        (
            "Please reply in French (every Friday) by default.",
            "French (every Friday)",
        ),
        (
            "Please reply in English (Monday morning) by default.",
            "English (Monday morning)",
        ),
        (
            "From now on, remember to reply in French every Friday.",
            "French every Friday",
        ),
        (
            "Always respond in English (Weekends).",
            "English (Weekends)",
        ),
        (
            "Please reply in French (today) by default.",
            "French (today)",
        ),
        (
            "From now on, remember to reply in French on Fridays.",
            "French on Fridays",
        ),
        (
            "Reply in French (this week) by default.",
            "French (this week)",
        ),
        ("Reply in French across all my Bots.", "French"),
        ("Please respond in French by default this time.", "French"),
        ("From now on, do not reply in French by default.", "French"),
        (r#""Remember to reply in French by default.""#, "French"),
        ("If I ask, respond in French by default.", "French"),
        (
            "Remember to reply in French by default for this Bot.",
            "French",
        ),
        (
            "From now on, remember to reply in French by defaultish.",
            "French",
        ),
        (
            "From now on, remember to reply in French in this Bot.",
            "French in this Bot",
        ),
        ("Always respond in French if I ask.", "French if I ask"),
        ("Reply in French only here by default.", "French only here"),
        (
            "Reply in French (temporarily) by default.",
            "French (temporarily)",
        ),
        (
            "My preferred language is French temporarily.",
            "French temporarily",
        ),
        ("Change my reply language to French here.", "French here"),
        (
            "Always respond in Mandarin occasionally.",
            "Mandarin occasionally",
        ),
        (
            "From now on, reply in French for one day.",
            "French for one day",
        ),
        (
            "From now on, remember to reply in French by default.",
            "French by default",
        ),
        ("From now on, remember to reply in 'French'.", "'French'"),
    ] {
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), text).await);
        let call = provider.next().await;
        let call = load_native(&mut provider, call, "remember_user_memory").await;
        propose(call, key, value, text.trim_matches('"')).await;
        let continued = provider.next().await;
        assert_tool_result(&continued, "UserMemory was not written");
        chat_reply(continued, &mut stream, "No change.").await;
    }

    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&reader), "Hello.").await);
    let call = provider.next().await;
    assert!(system_prompt(&call).contains(&format!(r#""{key}":"Chinese""#)));
    chat_reply(call, &mut stream, "Hello.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_uses_committed_order_when_older_tools_finish_later() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let first = daemon.create(&client).await;
    let second = daemon.create(&client).await;
    let first = bot_id(&first);
    let second = bot_id(&second);
    let key = "profile.preferred_name";
    let old = "Please call me Jules.";
    let new = "Please call me Morgan.";
    let mut earlier = ReplyStream::new(daemon.send(&client, first, old).await);
    let held = provider.next().await;
    let mut later = ReplyStream::new(daemon.send(&client, second, new).await);
    propose(provider.next().await, key, "Morgan", new).await;
    let continued = provider.next().await;
    assert_tool_result(&continued, "Saved UserMemory.");
    chat_reply(continued, &mut later, "Saved.").await;

    propose_all(held, &[(key, "Jules", old), (key, "Jules", old)]).await;
    let continued = provider.next().await;
    assert_eq!(
        continued.body["messages"]
            .to_string()
            .matches("An equal or newer user statement")
            .count(),
        2
    );
    assert!(system_prompt(&continued).contains("Morgan"));
    assert!(!system_prompt(&continued).contains("Jules"));
    chat_reply(continued, &mut earlier, "Already updated.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_source_order_survives_existing_history_and_deletion() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("memory/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let existing_bot = daemon.create(&client).await;
    let existing_bot_id = bot_id(&existing_bot);
    let mut stream = ReplyStream::new(
        daemon
            .send(&client, existing_bot_id, "Original message.")
            .await,
    );
    chat_reply(provider.next().await, &mut stream, "Original reply.").await;
    let old_history = daemon.read(&client, existing_bot_id).await;
    let previous_order = old_history["messages"][1]["id"].as_i64().unwrap();
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    assert_eq!(daemon.read(&client, existing_bot_id).await, old_history);

    let writer = daemon.create(&client).await;
    let statement = "Please call me Rowan.";
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), statement).await);
    propose(
        provider.next().await,
        "profile.preferred_name",
        "Rowan",
        statement,
    )
    .await;
    chat_reply(provider.next().await, &mut stream, "Saved.").await;
    let clear = "Forget my time zone.";
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), clear).await);
    forget(provider.next().await, "profile.time_zone", clear).await;
    let call = provider.next().await;
    assert_tool_result(&call, "Forgot UserMemory.");
    chat_reply(call, &mut stream, "Forgotten.").await;
    let history = daemon.read(&client, bot_id(&writer)).await;
    let forget_order = history["messages"][2]["id"].as_i64().unwrap();
    let last_id = history["messages"][3]["id"].as_i64().unwrap();
    assert!(history["messages"][0]["id"].as_i64().unwrap() > previous_order);
    let url = format!("{}/bots/{}", daemon.url, bot_id(&writer));
    let deleted = client.delete(&url).send().await.unwrap();
    assert_eq!(deleted.status(), reqwest::StatusCode::NO_CONTENT);
    let missing = client.get(&url).send().await.unwrap();
    assert_eq!(missing.status(), reqwest::StatusCode::NOT_FOUND);
    assert_eq!(
        missing.json::<serde_json::Value>().await.unwrap()["code"],
        "bot_not_found"
    );
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    let restarted = client
        .get(format!("{}/bots/{}", daemon.url, bot_id(&writer)))
        .send()
        .await
        .unwrap();
    assert_eq!(restarted.status(), reqwest::StatusCode::NOT_FOUND);
    let reader = daemon.create(&client).await;
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&reader), "Hello.").await);
    let call = provider.next().await;
    assert!(system_prompt(&call).contains("Rowan"));
    assert!(system_prompt(&call).contains(&json!({"profile.time_zone": forget_order}).to_string()));
    tool_call(
        call,
        "inspect_user_memory",
        json!({"key": "profile.preferred_name"}),
    )
    .await;
    let continued = provider.next().await;
    assert_eq!(
        inspection(&continued),
        json!([{
            "key": "profile.preferred_name", "value": "Rowan", "source": null,
        }])
    );
    chat_reply(
        continued,
        &mut stream,
        "I remember Rowan. Its original source is unavailable.",
    )
    .await;
    let history = daemon.read(&client, bot_id(&reader)).await;
    assert!(history["messages"][0]["id"].as_i64().unwrap() > last_id);
    daemon.stop().await;
}

#[tokio::test]
async fn a_shared_turn_verifies_memory_against_the_input_delivered_to_its_model_call() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let id = bot_id(&bot);
    let (earlier, later) = ("Please call me Cedar.", "Please call me Indigo.");
    let mut first = ReplyStream::new(daemon.send(&client, id, earlier).await);
    let call = provider.next().await;
    let mut second = ReplyStream::new(daemon.send(&client, id, later).await);
    call.text("Let me check.").await;

    let call = provider.next().await;
    assert_eq!(call.last_message()["content"], later);
    propose_all(
        call,
        &[
            ("profile.preferred_name", "Cedar", earlier),
            ("profile.preferred_name", "Indigo", later),
        ],
    )
    .await;
    let call = provider.next().await;
    assert_tool_result(&call, "UserMemory was not written");
    assert_tool_result(&call, "Saved UserMemory.");
    assert!(system_prompt(&call).contains("Indigo"));
    chat_reply(call, &mut second, "Saved Indigo.").await;
    assert_eq!(first.expect("committed").await["text"], "Saved Indigo.");
}

async fn propose(call: ProviderCall, key: &str, value: &str, evidence: &str) {
    propose_all(call, &[(key, value, evidence)]).await;
}

async fn propose_all(call: ProviderCall, proposals: &[(&str, &str, &str)]) {
    let calls: Vec<_> = proposals.iter().enumerate().map(|(index, (key, value, evidence))| {
        json!({
            "id": format!("call_memory_{index}"),
            "type": "function",
            "function": {
                "name": "remember_user_memory",
                "arguments": json!({"key": key, "value": value, "evidence": evidence}).to_string()
            }
        })
    }).collect();
    call.chat(
        json!({"role": "assistant", "tool_calls": calls}),
        "tool_calls",
    )
    .await;
}

async fn tool_call(call: ProviderCall, name: &str, args: serde_json::Value) {
    call.tools(&[("call_memory_operation", name, args)]).await;
}

async fn forget(call: ProviderCall, key: &str, evidence: &str) {
    tool_call(
        call,
        "forget_user_memory",
        json!({"key": key, "evidence": evidence}),
    )
    .await;
}

fn last_tool_result(call: &ProviderCall) -> &str {
    call.body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .rev()
        .find(|message| message["role"] == "tool")
        .expect("Rig returns a tool result")["content"]
        .as_str()
        .expect("tool result text")
}

fn inspection(call: &ProviderCall) -> serde_json::Value {
    serde_json::from_str(last_tool_result(call)).expect("inspect result is JSON")
}

fn assert_tool_result(call: &ProviderCall, expected: &str) {
    assert!(
        call.body["messages"]
            .as_array()
            .is_some_and(
                |messages| messages.iter().any(|message| message["role"] == "tool"
                    && message["content"].to_string().contains(expected))
            ),
        "Rig should return {expected:?} in its tool result: {}",
        call.body["messages"]
    );
}

pub(super) fn system_prompt(call: &ProviderCall) -> &str {
    call.body["messages"]
        .as_array()
        .and_then(|messages| messages.iter().find(|message| message["role"] == "system"))
        .and_then(|message| message["content"][0]["text"].as_str())
        .unwrap_or_default()
}
