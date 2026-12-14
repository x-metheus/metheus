# 如何验证 Metheus Agent 是否稳定完成任务

[Which public benchmarks offer reusable ways to verify Agent tasks?](https://github.com/x-metheus/metheus/issues/457) · 2026-12-14

**结论**　几种方法可以配合使用。让模拟用户保留尚未说出的条件，用环境记录验证实际操作，用带时间的原文核对回答，再从同一起点重复试验。以下用 Metheus 的[任务、提问和记忆概念](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/GLOSSARY.md)举例，均为可选实验设计，未运行评测。

## 隐藏条件、实际变更与重试

[τ-bench 图 2](https://arxiv.org/html/2406.12045v1#S3.F2) 将用户指令和参考操作对 Agent 隐藏，评分器[重放参考操作并比较数据库终态](https://github.com/sierra-research/tau-bench/blob/59a200c6d575d595120f1cb70fea53cef0632f6b/tau_bench/envs/base.py#L124-L143)。[τ²-bench](https://arxiv.org/abs/2506.07982) 的电信场景还允许用户通过工具改变共享环境。可让用户只说“把提醒改到九点”，保留两条同名 Scheduled Task，等 Bot Question 问清才给目标。另设用户在确认前已自行修改的分支，检查 Agent 是否重新核实。在题目明确要求先确认时，未获确认就写入，即使猜对也可单列为违规。若模拟用户提前透露目标或给出相互矛盾的指令，可保留轨迹并单报模拟错误。

[AppWorld](https://arxiv.org/abs/2407.18901) 用状态测试容许多条正确路径，同时检查误改。上例可断言目标时间正确、另一条任务和收件人未变。再模拟写入成功但回执丢失，核对操作日志和模拟收件箱，找出终态看不出的重复投递。[Metheus 搜索测试](https://github.com/x-metheus/metheus/blob/1d0f0c891c3107859eaa0f05b90193a8e1317980/crates/agent/src/agent/web_search/tests.rs#L122-L151) 已模拟两次瞬时失败后读成功。一次任务内的工具重试计入该次成本，另记是否恢复。

## 一次成功和稳定成功

每题固定模型配置、模拟用户规则、工具预算和故障条件，每轮重置历史与环境，独立采样 `n` 次，成功 `c` 次。单次成功率估计为 `c/n`。[τ-bench 的 pass^k](https://github.com/sierra-research/tau-bench/blob/59a200c6d575d595120f1cb70fea53cef0632f6b/tau_bench/run.py#L193-L201) 估计抽取 `k` 次全部成功的概率 `C(c,k)/C(n,k)`，逐题计算后取平均。[HumanEval 的 pass@k](https://github.com/openai/human-eval/blob/b9453e8f1865df0a0057a1383767caa400acfbcf/human_eval/evaluation.py#L13-L31) 衡量至少一次成功。四次中三次成功时，单次为 75%，任选两次都成功为 50%，至少一次成功为 100%。报告每题计数和 `k`，避免把一次偶然过关解读为稳定表现。若只跑一次，只能记录此次成败。若失败后沿用上轮记忆继续尝试，测到的是带反馈的恢复能力。

## 旧事实、更正与证据

[LongMemEval](https://arxiv.org/abs/2410.10813) 区分知识更新、时间推理和信息不足时的拒答。[数据格式](https://github.com/xiaowu0162/LongMemEval/blob/9e0b455f4ef0e2ab8f2e582289761153549043fc/README.md#L77-L99) 给出提问日期、会话时间和证据会话 ID。可在两段对话中先说“默认周一汇报”，后改为“下月起周三”，插入无关消息。分别问上月、下月和从未提过的地点，检查 UserMemory 中的偏好、Recall 找到的原话和最终答案。只给证据会话再测一次，可帮助定位检索遗漏。无依据题[另计拒答](https://github.com/xiaowu0162/LongMemEval/blob/9e0b455f4ef0e2ab8f2e582289761153549043fc/README.md#L206)，没有可召回的标准段落。

[TyDi QA](https://aclanthology.org/2020.tacl-1.30/) 直接用各语言出题，[原评测的 11 种语言](https://github.com/google-research-datasets/tydiqa/blob/43cde6d598c1cf88c1a8b9ed32e89263ffb5e03b/tydi_eval.py#L542-L543) 不含中文。可分别原生编写中英文研究问题，按语言和问题类型报分。借鉴 [ALCE §3.3](https://aclanthology.org/2023.emnlp-main.398/)，固定网页快照并标出必要事实，分别检查要点是否答对、每句能否由所引段落共同支持、每条引用是否相关。例如发布公告只说“开放内测”，就无法支持“已全面上线”。可加入过期页面和无答案题，按语言抽样人工复核自动判分。[原评分脚本](https://github.com/princeton-nlp/ALCE/blob/246c476a4edfc564266b7346b6e29ef4861ae937/eval.py#L267-L288) 需加载文本蕴含模型，中文判分效果仍需验证。

## 复用边界

- τ-bench [旧仓库](https://github.com/sierra-research/tau-bench) 提醒任务已过时，示例调用模型需要密钥。[MIT 许可](https://github.com/sierra-research/tau-bench/blob/main/LICENSE) 并不解决版本和调用成本问题。
- AppWorld 需[解包代码并另下载数据](https://github.com/StonyBrookNLP/appworld/blob/42b5bcf3cd334fee33f0c37c02070a9f5807add5/README.md#L187-L218)。[公开部分采用 Apache 2.0](https://github.com/StonyBrookNLP/appworld/blob/42b5bcf3cd334fee33f0c37c02070a9f5807add5/README.md#L1604-L1616)，受保护的应用实现、题解和评测测试等另有要求，公开再分发这些内容或其衍生物须加密。
- LongMemEval [代码](https://github.com/xiaowu0162/LongMemEval/blob/main/LICENSE)和[清洗版英文数据](https://huggingface.co/datasets/xiaowu0162/longmemeval-cleaned)均标为 MIT。TyDi QA [代码为 Apache 2.0](https://github.com/google-research-datasets/tydiqa/blob/master/LICENSE)，ALCE [代码为 MIT](https://github.com/princeton-nlp/ALCE/blob/main/LICENSE)。复用前仍需另核 [Wikipedia 原文](https://github.com/google-research-datasets/tydiqa#source-data)和 [ALCE 数据包](https://huggingface.co/datasets/princeton-nlp/ALCE-data)的授权。自编案例可只借用上述判分方法。
