Read Ene-Agent-Plan.md and Ene-Runtime.mmd completely.

Source Code of ene: ~/ws/src/rust/ene/

Execute the implementation roadmap against the current Ene
repository.

1. Inspect existing architecture and applicable AGENTS.md files.
2. Identify existing, partial and missing implementations.
3. Start with B01 and reproduce the billing issue through tests.
4. Implement each task in dependency order.
5. Extend existing functionality wherever possible.
6. Preserve backward compatibility and user configuration.
7. Run regression tests after every implementation phase.
8. Maintain IMPLEMENTATION_PROGRESS.md across sessions.
9. Record architectural decisions and benchmark results.
10. Continue until all acceptance criteria are satisfied or
    a genuine blocker requires user intervention.

Do not declare a task complete without verification evidence.
Do not introduce unnecessary abstractions or dependencies.
Do not silently authorize paid inference.
Do not replace working subsystems without justification.

Primary provider: OpenCode
Secondary provider: ChatGPT Plus
Offline provider: Local Qwen

Begin with repository inspection and B01.

After Completion Move this ./* ~/ws/src/rust/ene/ImproveMentPlan/Completed/`<Plan Number>`