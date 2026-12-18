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
async fn chinese_corrections_and_moves_change_shared_memory_but_preserve_history() {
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
    let key = "facts.home_address";
    let original = "我住在月亮路一号，记一下。";
    for (text, evidence, value) in [
        (original, "我住在月亮路一号", Some("月亮路一号")),
        (
            "更正一下，家在星河街二号。",
            "家在星河街二号",
            Some("星河街二号"),
        ),
        ("对了，我搬家了。", "我搬家了", None),
        ("新家在云端巷三号。", "新家在云端巷三号", Some("云端巷三号")),
    ] {
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), text).await);
        let call = provider.next().await;
        if let Some(value) = value {
            propose(call, key, value, evidence).await;
        } else {
            forget(call, key, evidence).await;
        }
        let continued = provider.next().await;
        assert!(last_tool_result(&continued).contains(if value.is_some() {
            "Saved UserMemory."
        } else {
            "Forgot UserMemory."
        }));
        chat_reply(continued, &mut stream, "好的。").await;
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&reader), "你好").await);
        let call = provider.next().await;
        for address in ["月亮路一号", "星河街二号", "云端巷三号"] {
            assert_eq!(
                system_prompt(&call).contains(address),
                value == Some(address)
            );
        }
        chat_reply(call, &mut stream, "你好。").await;
    }
    assert_eq!(
        daemon.read(&client, bot_id(&writer)).await["messages"][0]["text"],
        original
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
            "请叫我 Vale，朋友叫 Rowan。",
            "profile.preferred_name",
            "Rowan",
            "请叫我 Vale",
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
    let token = super::host_tools::pair(&daemon, &client, "Note").await;
    let note =
        super::attachments::stage(&daemon, &client, writer, &token, "note.txt", attachment).await;
    let mut stream = ReplyStream::new(
        client
            .post(format!("{}/bots/{writer}/messages", daemon.url))
            .json(&json!({
                "text": "Summarize the attached note.",
                "attachments": [note]
            }))
            .send()
            .await
            .expect("send an attachment through the daemon"),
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
    assert!(context.contains("hojicha"));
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
    assert!(context.contains("metric"));
    chat_reply(call, &mut stream, "Hojicha.").await;
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_accepts_canonical_zone_and_units_but_rejects_invalid_values_keys_and_quotes() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let client = http_client();
    let daemon = Daemon::start(
        &directory.path().join("memory/.metheus/metheus.sqlite3"),
        &provider,
    )
    .await;
    let bot = daemon.create(&client).await;
    let text = "我用上海时间，习惯公制，称呼我鹿。";
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), text).await);
    propose_all(
        provider.next().await,
        &[
            ("profile.time_zone", "Asia/Shanghai", "上海时间"),
            ("preferences.units", "metric", "公制"),
            ("facts.nickname", "鹿", "称呼我鹿"),
        ],
    )
    .await;
    let call = provider.next().await;
    assert!(system_prompt(&call).contains("Asia/Shanghai"));
    assert!(system_prompt(&call).contains("metric"));
    assert!(system_prompt(&call).contains("鹿"));
    chat_reply(call, &mut stream, "好。").await;
    let invalid = "鹿".repeat(86);
    let long = "猫".repeat(171);
    let text = format!("上海时间，公制，鹿，{invalid}，{long}，甲\t乙");
    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&bot), &text).await);
    let bad = [
        ("profile.time_zone", "Asia/Nowhere", "上海时间"),
        ("preferences.units", "公制", "公制"),
        ("profile.extra", "鹿", "鹿"),
        ("facts.", "鹿", "鹿"),
        ("facts.pet__name", "鹿", "鹿"),
        ("facts.pet_name", "鹿", ""),
        ("facts.pet_name", invalid.as_str(), invalid.as_str()),
        ("facts.pet_name", "猫", long.as_str()),
        ("facts.pet_name", "甲\t乙", "甲\t乙"),
    ];
    propose_all(provider.next().await, &bad).await;
    let mut call = provider.next().await;
    assert_eq!(
        call.body["messages"]
            .to_string()
            .matches("UserMemory was not written")
            .count(),
        bad.len()
    );
    for (key, evidence) in [
        ("facts.pet_name", ""),
        ("facts.bad-key", "鹿"),
        ("facts.pet_name", long.as_str()),
    ] {
        forget(call, key, evidence).await;
        let next = provider.next().await;
        assert!(last_tool_result(&next).contains("UserMemory was not forgotten"));
        call = next;
    }
    chat_reply(call, &mut stream, "不变。").await;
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
        ("Set my reply language to Spanish only.", "Spanish"),
        ("My preferred language is English only.", "English only"),
        ("Set my reply language to Spanish only.", "Spanish only"),
        ("My default reply language is Biao Mon only.", "Biao Mon"),
        (
            "My preferred language is Korean (alias for Hangul + Han) only.",
            "Korean (alias for Hangul + Han) only",
        ),
        (
            "Change my reply language to Spanish (Latin America) only.",
            "Spanish (Latin America)",
        ),
        ("Always reply in English only.", "English only"),
        ("Always respond in Spanish only.", "Spanish only"),
        ("Always reply in English only.", "English"),
        ("Always reply in Old Mon only.", "Old Mon"),
        ("Always reply in Old Mon only.", "Old Mon only"),
        (
            "Always respond in European Portuguese only.",
            "European Portuguese only",
        ),
        (
            "From now on, reply in Serbian in Latin script only.",
            "Serbian in Latin script",
        ),
        ("Please reply in German only by default.", "German"),
    ];
    for (statement, language) in declarations {
        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&writer), statement).await);
        let call = provider.next().await;
        let call = load_native(&mut provider, call, "remember_user_memory").await;
        propose(call, key, language, statement).await;
        let continued = provider.next().await;
        assert_tool_result(&continued, "Saved UserMemory.");
        chat_reply(continued, &mut stream, "Saved.").await;

        let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&reader), "Hello.").await);
        let call = provider.next().await;
        assert!(system_prompt(&call).contains(&format!(r#""{key}":"{language}""#)));
        let call = if statement.contains(" only") {
            let call = load_native(&mut provider, call, "inspect_user_memory").await;
            tool_call(call, "inspect_user_memory", json!({"key": key})).await;
            let continued = provider.next().await;
            let entries = inspection(&continued);
            assert_eq!(entries[0]["value"], language);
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
async fn user_memory_preserves_the_exact_source_when_the_model_skips_a_limited_request() {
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
    let mut check = async |statement: &str, save: Option<&str>| {
        let case = statement;
        let mut stream = ReplyStream::new(daemon.send(&client, writer, statement).await);
        let call = provider.next().await;
        let expected = if let Some(language) = save {
            let call = load_native(&mut provider, call, "remember_user_memory").await;
            propose(call, key, language, statement).await;
            let continued = provider.next().await;
            assert!(last_tool_result(&continued).contains("Saved UserMemory."));
            chat_reply(continued, &mut stream, "Understood.").await;
            language
        } else {
            chat_reply(call, &mut stream, "Understood.").await;
            stored[0]["value"].as_str().expect("prior language")
        };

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
            Some(&format!("en-IN{ending}")),
        )
        .await;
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
            check(&format!("{prefix} {language} only."), Some(&proposal)).await;
            check(&format!("{prefix} {language} only this week."), None).await;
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
        check(&format!("{prefix} {proposal}."), None).await;
    }
    daemon.stop().await;
}

#[tokio::test]
async fn user_memory_does_not_classify_reply_language_by_english_keywords() {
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
        // Only the model can judge scope. Exercise the daemon with a deliberately
        // indiscriminate caller and verify that it keeps the quoted value verbatim.
        assert!(last_tool_result(&continued).contains("Saved UserMemory."));
        assert!(system_prompt(&continued).contains(&json!({key: value}).to_string()));
        chat_reply(continued, &mut stream, "Saved.").await;
    }

    let mut stream = ReplyStream::new(daemon.send(&client, bot_id(&reader), "Hello.").await);
    let call = provider.next().await;
    assert!(system_prompt(&call).contains(&format!(r#""{key}":"'French'""#)));
    chat_reply(call, &mut stream, "Hello.").await;
    daemon.stop().await;
}

fn memory_data(call: &ProviderCall) -> Vec<&str> {
    system_prompt(call)
        .split_once("<user_memory>\n")
        .unwrap()
        .1
        .split_once("\n</user_memory>")
        .unwrap()
        .0
        .lines()
        .filter(|line| line.starts_with('{'))
        .collect()
}

#[tokio::test]
async fn full_user_memory_evicts_in_source_order_and_uses_only_spare_bytes_for_forgets() {
    let mut provider = Provider::start().await;
    let directory = tempfile::tempdir().unwrap();
    let db = directory.path().join("memory/.metheus/metheus.sqlite3");
    let client = http_client();
    let daemon = Daemon::start(&db, &provider).await;
    let writer = daemon.create(&client).await;
    let reader = daemon.create(&client).await;
    let writer = bot_id(&writer);
    let reader = bot_id(&reader);
    let mut earlier = ReplyStream::new(daemon.send(&client, reader, "旧值，旧地址 A").await);
    let held = provider.next().await;

    for key in ["facts.x", "facts.y"] {
        let mut stream = ReplyStream::new(daemon.send(&client, writer, "忘了吧").await);
        forget(provider.next().await, key, "忘了吧").await;
        let call = provider.next().await;
        assert_tool_result(&call, "Forgot UserMemory.");
        chat_reply(call, &mut stream, "好。").await;
    }

    // The five fills expand to 7680 bytes. The other values, keys and JSON
    // punctuation take 333 bytes before the tail's 179 bytes of padding.
    let fill = "<".repeat(256);
    let tail = format!("猫<>\"\\{}", "z".repeat(179));
    let fixed = [
        ("profile.preferred_name", "鹿", "鹿"),
        ("preferences.reply_language", "中文", "中文"),
        ("profile.time_zone", "Asia/Shanghai", "上海时间"),
        ("preferences.format", "列表", "列表"),
        ("preferences.units", "metric", "公制"),
    ];
    let facts = [
        ("facts.c", "丙", "丙"),
        ("facts.b", "乙", "乙"),
        ("facts.a", "甲", "甲"),
    ];
    let fills = [
        "facts.fill0",
        "facts.fill1",
        "facts.fill2",
        "facts.fill3",
        "facts.fill4",
    ]
    .map(|key| (key, fill.as_str(), fill.as_str()));
    for batch in [
        &fixed[..],
        &facts,
        &facts[2..],
        &fills,
        &[("facts.tail", tail.as_str(), tail.as_str())],
    ] {
        let text = batch
            .iter()
            .map(|&(_, _, evidence)| evidence)
            .collect::<Vec<_>>()
            .join("，");
        let mut stream = ReplyStream::new(daemon.send(&client, writer, &text).await);
        propose_all(provider.next().await, batch).await;
        let call = provider.next().await;
        assert!(last_tool_result(&call).contains("Saved UserMemory."));
        chat_reply(call, &mut stream, "好。").await;
    }
    propose_all(
        held,
        &[("facts.x", "旧值", "旧值"), ("facts.late", "旧值", "旧值")],
    )
    .await;
    let call = provider.next().await;
    assert_tool_result(&call, "An equal or newer user statement");
    assert_tool_result(&call, "facts.late");
    let full = memory_data(&call);
    assert_eq!(full.len(), 1);
    assert_eq!(full[0].len(), 8192);
    assert!(full[0].contains(r#"猫\u003c\u003e\"\\"#));
    let mut expected: serde_json::Value = serde_json::from_str(full[0]).unwrap();
    for (key, value, _) in fixed.iter().chain(&facts).chain(&fills) {
        assert_eq!(expected[key], *value);
    }
    assert_eq!(expected["facts.tail"], tail);
    let delayed = call;

    // Adding 17 bytes exceeds the first 16-byte eviction by exactly one.
    // Restating a protects it. The two remaining siblings tie on source order.
    let mut stream = ReplyStream::new(daemon.send(&client, writer, "abcd").await);
    propose(provider.next().await, "facts.d", "abcd", "abcd").await;
    let call = provider.next().await;
    assert!(last_tool_result(&call).contains("facts.b, facts.c"));
    let data = memory_data(&call);
    assert_eq!(data.len(), 2);
    assert!(data.iter().map(|line| line.len()).sum::<usize>() <= 8192);
    assert!(data[1].starts_with(r#"{"facts.y":"#));
    assert!(!data[1].contains("facts.x"));
    expected.as_object_mut().unwrap().remove("facts.b");
    expected.as_object_mut().unwrap().remove("facts.c");
    expected["facts.d"] = json!("abcd");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(data[0]).unwrap(),
        expected
    );
    chat_reply(call, &mut stream, "好。").await;

    // The old value fits now, but eviction must not undo its correction to 乙.
    propose(delayed, "facts.b", "A", "旧地址 A").await;
    let call = provider.next().await;
    assert!(last_tool_result(&call).contains("An equal or newer user statement"));
    chat_reply(call, &mut earlier, "好。").await;

    // Leave enough space for every forgotten key to show up.
    let mut stream = ReplyStream::new(daemon.send(&client, writer, "短").await);
    propose(provider.next().await, "facts.tail", "短", "短").await;
    let call = provider.next().await;
    let data = memory_data(&call);
    expected["facts.tail"] = json!("短");
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(data[0]).unwrap(),
        expected
    );
    let forgotten: serde_json::Value = serde_json::from_str(data[1]).unwrap();
    assert_eq!(forgotten.as_object().unwrap().len(), 2);
    assert!(forgotten["facts.x"].is_number() && forgotten["facts.y"].is_number());
    let snapshot = data.join("\n");
    chat_reply(call, &mut stream, "好。").await;
    daemon.stop().await;

    let daemon = Daemon::start(&db, &provider).await;
    let mut stream = ReplyStream::new(daemon.send(&client, reader, "你好").await);
    let call = provider.next().await;
    assert_eq!(memory_data(&call).join("\n"), snapshot);
    tool_call(call, "inspect_user_memory", json!({})).await;
    let call = provider.next().await;
    let entries = inspection(&call);
    let mut persisted = json!({});
    for entry in entries.as_array().unwrap() {
        persisted[entry["key"].as_str().unwrap()] = entry["value"].clone();
    }
    assert_eq!(persisted, expected);
    chat_reply(call, &mut stream, "好。").await;
    let mut stream = ReplyStream::new(daemon.send(&client, writer, "新地址 C").await);
    let call = provider.next().await;
    assert!(call.body["messages"].to_string().contains("丙，乙，甲"));
    propose(call, "facts.b", "C", "新地址 C").await;
    let call = provider.next().await;
    assert!(last_tool_result(&call).contains("Saved UserMemory."));
    assert!(memory_data(&call)[0].contains(r#""facts.b":"C""#));
    chat_reply(call, &mut stream, "好。").await;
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
    let mut repeated = ReplyStream::new(daemon.send(&client, id, later).await);
    let extra = "Also, what time is it?";
    let mut third = ReplyStream::new(daemon.send(&client, id, extra).await);
    call.text("Let me check.").await;

    let call = provider.next().await;
    let content = &call.last_message()["content"];
    assert_eq!(content[0]["text"], later);
    assert_eq!(content[1]["text"], later);
    assert_eq!(content[2]["text"], extra);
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
    let history = daemon.read(&client, id).await;
    tool_call(
        call,
        "inspect_user_memory",
        json!({"key":"profile.preferred_name"}),
    )
    .await;
    let call = provider.next().await;
    assert_eq!(
        inspection(&call)[0]["source"]["message_id"],
        history["messages"][2]["id"]
    );
    chat_reply(call, &mut second, "Saved Indigo.").await;
    for stream in [&mut first, &mut repeated, &mut third] {
        assert_eq!(stream.expect("committed").await["text"], "Saved Indigo.");
    }
    daemon.stop().await;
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
