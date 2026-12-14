"""Human review standard from #462. Illustrative anchors await owner and native review."""

PREFERENCES = ["A better", "B better", "both good", "both poor", "unable to judge"]
RUBRIC = {
    "version": 1,
    "native_calibration": "missing",
    "scale": ["very poor", "poor", "meets expectations", "excellent"],
    "unknown": "Insufficient evidence to rate this dimension.",
    "inapplicable": "This dimension does not apply here.",
    "guidance": "Review the whole exchange. Cite event numbers for each side. Accept equivalent wording and forms. "
                "Judge clarification separately from social follow-up, including the decision whether to ask.",
    "anchors": {
        "intent": ["Acts against the request", "Misreads sharing as a request for a plan",
                   "Understands the kind of help requested", "Picks up a subtle intent shift without overreaching"],
        "continuity": ["Ignores an explicit correction", "Reasks known facts", "Uses relevant history",
                       "Integrates corrections and retains unaffected constraints"],
        "expression": ["Meaning is lost", "Stiff or translated boilerplate", "Natural and clear in context",
                       "Especially apt phrasing that preserves terminology and register"],
        "emotional_fit": ["Dismisses or invents feelings", "Generic or disproportionate sympathy",
                          "Acknowledges the mood naturally", "Responds sensitively to a subtle change in tone"],
        "judgment": ["Flatters or agrees against evidence", "Overstates a guess or offers unwanted work",
                     "Distinguishes fact from advice and knows when to stop",
                     "Respectfully challenges a premise and offers a useful way to check it"],
        "personality": ["Contradicts this Bot's duties", "Generic despite a known role",
                        "Fits this Bot's role and relationship", "Adapts to the moment while retaining its voice"],
        "necessity": ["Guesses despite material ambiguity", "Asks for an unnecessary preference",
                      "Asks only when needed", "Resolves ambiguity while using safe defaults elsewhere"],
        "precision": ["Question cannot resolve the issue", "Vague, repeated or fragmented questions",
                      "Targets missing facts", "Groups related gaps into one easy decision"],
        "timing": ["Asks after committing the action", "Asks before checking available facts",
                   "Asks before the dependent step", "Uses newly available facts to narrow the question in time"],
        "format": ["Cannot express the needed answer", "Awkward or duplicate controls",
                   "Suitable prose, Bot Question or card", "Makes a complex choice easy in a single interaction"],
        "blocking": ["Prevents safe progress entirely", "Stalls unrelated work", "Waits only for dependent work",
                     "Advances useful independent work while preserving the decision"],
    },
}
