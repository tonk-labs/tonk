(self) => {
  const kept = window.__tonkAgentAnswers;
  return kept && kept.request === self.agentRequest() ? kept : null;
}
