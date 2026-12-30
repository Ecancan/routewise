export const CLIENT_TARGETS = {
  openidea: { name: 'OpenIDEA', next: 'Select the Routewise ACP agent in the OpenIDEA agent picker.', acp: true },
  zed: { name: 'Zed', next: 'Open the agent panel and choose the Routewise ACP agent.', acp: true },
  jetbrains: { name: 'JetBrains', next: 'Register or select the Routewise ACP agent in an ACP-enabled IDE.', acp: true },
  vscode: { name: 'VS Code', next: 'In Cline, select OpenAI Compatible and enter the exported base URL, model ID and client key. The extension is not installed automatically.', acp: false },
  hermes: { name: 'Hermes', next: 'Merge the exported model-alias.yaml into your Hermes profile, set ROUTEWISE_CLIENT_API_KEY privately and select /model routewise-client.', acp: false },
  opencode: { name: 'OpenCode', next: 'Select Routewise and an advertised model in the OpenCode model picker.', acp: false },
  acp: { name: 'Generic ACP', next: 'Register the local Routewise stdio adapter in your ACP host.', acp: true },
  openai: { name: 'OpenAI-compatible', next: 'Use the displayed /v1 base URL and store the client token in your SDK or app’s credential store.', acp: false },
} as const
export type ClientKind = keyof typeof CLIENT_TARGETS
export const selectClass = 'min-h-9 w-full rounded-md border border-input bg-background px-3 text-sm focus-visible:outline-2 focus-visible:outline-ring'
