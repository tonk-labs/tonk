(self) => {
  // What the person has answered so far, kept on the page rather than on
  // this element. A browser that just signed in swaps its library for the
  // account's, and the settings can be drawn anew in the middle of that:
  // the new element goes on from here instead of asking from the start.
  // Spaces not listed at the moment keep their earlier answer.
  const request = self.agentRequest();
  const step = self.querySelector('[data-agent-approval]')?.dataset.agentStep;
  if (!request || !['agent', 'spaces'].includes(step)) return;
  const spaces = new Map(self.agentKept()?.spaces);
  for (const row of self.querySelectorAll('[data-agent-spaces] [data-key]')) {
    const access = row.querySelector('input:checked')?.dataset.access;
    if (access) spaces.set(row.dataset.key, access);
  }
  const name = self.querySelector('[data-agent-name]')?.value ?? '';
  window.__tonkAgentAnswers = { request, step, name, agent: self.agentChosen(), spaces };
}
