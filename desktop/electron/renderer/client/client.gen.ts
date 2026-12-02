// AUTO-GENERATED from protocol.schema.json — do not edit by hand.
// Regenerate with: npm run gen:client

export const PROTOCOL_VERSION = 1;

export interface ProtocolMethodMeta {
  params: unknown;
  result: unknown;
  streaming: boolean;
  permissions: string[];
}

export const PROTOCOL_METHODS: Record<string, ProtocolMethodMeta> = {
  "session.list": { params: {"type":"object","properties":{"workspaceId":{"type":"string"},"origin":{"type":"string"}},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["session:read"] },
  "session.messages": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"limit":{"type":"integer"},"before":{"type":"integer"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "session.archiveMessages": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "session.fork": { params: {"type":"object","properties":{"sourceId":{"type":"string"},"beforeMsgId":{"type":"integer"},"task":{"type":"string"}},"required":["sourceId","beforeMsgId","task"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.delete": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.rename": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"title":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.archive": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.unarchive": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.attachWorkspace": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"workspaceId":{"type":"string"}},"required":["sessionId","workspaceId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.listArchived": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["session:read"] },
  "session.execute": { params: {"type":"object","properties":{"task":{"type":"string"},"sessionId":{"type":"string"},"executionMode":{"type":"string"},"agent":{"type":"string"},"isolation":{"type":"boolean"},"agentPreset":{"type":"string"},"permissionPreset":{"type":"string"},"clientRequestId":{"type":"string"},"origin":{"type":"string"}},"required":["task"],"additionalProperties":false}, result: {"type":"object","properties":{"subscription":{"type":"string"}},"required":["subscription"],"additionalProperties":false}, streaming: true, permissions: ["session:execute"] },
  "session.cancel": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:execute"] },
  "session.steer": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"task":{"type":"string"}},"required":["sessionId","task"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:execute"] },
  "session.queueList": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"text":{"type":"string"}},"required":[],"additionalProperties":false}}, streaming: false, permissions: ["session:execute"] },
  "session.queueAdd": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"text":{"type":"string"}},"required":["sessionId","text"],"additionalProperties":false}, result: {"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}, streaming: false, permissions: ["session:execute"] },
  "session.queueUpdate": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"messageId":{"type":"string"},"text":{"type":"string"}},"required":["sessionId","messageId","text"],"additionalProperties":false}, result: {"type":"object","properties":{"updated":{"type":"boolean"}},"required":["updated"],"additionalProperties":false}, streaming: false, permissions: ["session:execute"] },
  "session.queueRemove": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"messageId":{"type":"string"}},"required":["sessionId","messageId"],"additionalProperties":false}, result: {"type":"object","properties":{"removed":{"type":"boolean"}},"required":["removed"],"additionalProperties":false}, streaming: false, permissions: ["session:execute"] },
  "session.queueFlush": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {"type":"object","properties":{"flushed":{"type":"boolean"}},"required":["flushed"],"additionalProperties":false}, streaming: false, permissions: ["session:execute"] },
  "session.queueFlushNow": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {"type":"object","properties":{"flushed":{"type":"boolean"}},"required":["flushed"],"additionalProperties":false}, streaming: false, permissions: ["session:execute"] },
  "terminal.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "terminal.kill": { params: {"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:execute"] },
  "doctor.run": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "review.run": { params: {"type":"object","properties":{"target":{},"dimensions":{},"cwd":{"type":"string"}},"required":["target"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:execute"] },
  "goal.set": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"objective":{"type":"string"},"tokenBudget":{"type":"integer"}},"required":["sessionId","objective"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:execute"] },
  "goal.get": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "goal.clear": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:execute"] },
  "session.setExecutionMode": { params: {"type":"object","properties":{"mode":{"type":"string"}},"required":["mode"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.getExecutionMode": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "session.setApprovalMode": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"mode":{"type":"string"}},"required":["sessionId","mode"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.setPermissionPreset": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"preset":{"type":"string"}},"required":["sessionId","preset"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.getPermission": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "settings.get": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "settings.update": { params: {"type":"object","properties":{"patch":{"type":"object"}},"required":["patch"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["models:write"] },
  "session.confirmPlan": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.search": { params: {"type":"object","properties":{"query":{"type":"string"},"limit":{"type":"integer"}},"required":["query"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "sessions.running": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{"type":"string"}}, streaming: false, permissions: ["session:read"] },
  "session.waitTurn": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"timeoutMs":{"type":"integer"}},"required":["sessionId"],"additionalProperties":false}, result: {"type":"object","properties":{"ended":{"type":"boolean"},"reason":{"type":"string"}},"required":["ended","reason"],"additionalProperties":false}, streaming: false, permissions: ["session:read"] },
  "session.timeline": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["session:read"] },
  "session.trace": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "session.archiveTrace": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "session.compact": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"keepRecent":{"type":"integer"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "session.usage": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "session.export": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"cwd":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "approval.respond": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"allowed":{"type":"boolean"},"remember":{"type":"boolean"}},"required":["sessionId","allowed"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["approval:respond"] },
  "approval.pendingState": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["approval:respond"] },
  "plan.reviewDecision": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"requestId":{"type":"string"},"approved":{"type":"boolean"},"feedback":{"type":"string"},"preset":{"type":"string"}},"required":["sessionId","approved"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "interaction.respond": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"questionId":{"type":"string"},"answer":{"type":"string"}},"required":["sessionId","questionId","answer"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["approval:respond"] },
  "lan.state": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["lan:chat"] },
  "lan.messages": { params: {"type":"object","properties":{"peerId":{"type":"string"},"sinceId":{"type":"integer"}},"required":["peerId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["lan:chat"] },
  "lan.send": { params: {"type":"object","properties":{"peerId":{"type":"string"},"kind":{"type":"string"},"text":{"type":"string"},"imageBase64":{"type":"string"},"mime":{"type":"string"}},"required":["peerId","kind"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["lan:chat"] },
  "lan.attachment": { params: {"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["lan:chat"] },
  "lan.markRead": { params: {"type":"object","properties":{"peerId":{"type":"string"}},"required":["peerId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["lan:chat"] },
  "approval.listRules": { params: {"type":"object","properties":{"sessionId":{"type":"string"}},"required":["sessionId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:read"] },
  "approval.revokeRule": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"ruleId":{"type":"string"}},"required":["sessionId","ruleId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["session:write"] },
  "agentPresets.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"object","properties":{"presets":{"type":"array","items":{"type":"object","properties":{"id":{"type":"string"},"agent":{"type":"string"},"name":{"type":"string"},"description":{"type":"string"},"source":{"type":"string"},"broken":{"type":"string"},"isDefault":{"type":"boolean"}},"required":["id","agent","name","description","source","isDefault"],"additionalProperties":false}},"default":{"type":"string"}},"required":["presets","default"],"additionalProperties":false}, streaming: false, permissions: ["agents:read"] },
  "tools.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["tools:read"] },
  "tools.call": { params: {"type":"object","properties":{"name":{"type":"string"},"arguments":{},"sessionId":{"type":"string"},"timeoutMs":{"type":"integer"}},"required":["name"],"additionalProperties":false}, result: {"type":"object","properties":{"ok":{"type":"boolean"},"value":{},"content":{"type":"array","items":{}},"meta":{},"error":{}},"required":["ok","content"],"additionalProperties":false}, streaming: false, permissions: ["tool:call"] },
  "pluginTask.run": { params: {"type":"object","properties":{"plugin":{"type":"string"},"task":{"type":"string"},"runId":{"type":"string"},"permissionPreset":{"type":"string"},"agent":{"type":"string"},"agentPreset":{"type":"string"},"clientRequestId":{"type":"string"}},"required":["plugin","task"],"additionalProperties":false}, result: {"type":"object","properties":{"runId":{"type":"string"},"subscription":{"type":"string"},"queued":{"type":"boolean"},"queuePosition":{"type":"integer"},"queueId":{"type":"string"}},"required":["runId","queued"],"additionalProperties":false}, streaming: true, permissions: ["task:run"] },
  "pluginTask.proxyFetch": { params: {"type":"object","properties":{"plugin":{"type":"string"},"url":{"type":"string"},"method":{"type":"string"},"headers":{},"body":{"type":"string"},"timeoutMs":{"type":"integer"},"downloadTo":{"type":"string"},"maxBytes":{"type":"integer"}},"required":["plugin","url"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["plugin:net"] },
  "pluginTask.netPolicy": { params: {"type":"object","properties":{"plugin":{"type":"string"},"enabled":{"type":"boolean"}},"required":["plugin"],"additionalProperties":false}, result: {"type":"object","properties":{"plugin":{"type":"string"},"enabled":{"type":"boolean"}},"required":["plugin","enabled"],"additionalProperties":false}, streaming: false, permissions: ["plugins:write"] },
  "pluginTask.wait": { params: {"type":"object","properties":{"plugin":{"type":"string"},"runId":{"type":"string"},"timeoutMs":{"type":"integer"}},"required":["plugin","runId"],"additionalProperties":false}, result: {"type":"object","properties":{"ended":{"type":"boolean"},"reason":{"type":"string"},"finalAssistant":{}},"required":["ended","reason"],"additionalProperties":false}, streaming: false, permissions: ["task:read"] },
  "pluginTask.messages": { params: {"type":"object","properties":{"plugin":{"type":"string"},"runId":{"type":"string"},"limit":{"type":"integer"},"before":{"type":"integer"}},"required":["plugin","runId"],"additionalProperties":false}, result: {"type":"object","properties":{"messages":{"type":"array","items":{}},"total":{"type":"integer"},"hasMore":{"type":"boolean"}},"required":["messages","total","hasMore"],"additionalProperties":false}, streaming: false, permissions: ["task:read"] },
  "pluginTask.cancel": { params: {"type":"object","properties":{"plugin":{"type":"string"},"runId":{"type":"string"}},"required":["plugin","runId"],"additionalProperties":false}, result: {"type":"object","properties":{"cancelled":{"type":"boolean"},"cancelledQueued":{"type":"integer"}},"required":["cancelled","cancelledQueued"],"additionalProperties":false}, streaming: false, permissions: ["task:run"] },
  "pluginTask.approve": { params: {"type":"object","properties":{"plugin":{"type":"string"},"runId":{"type":"string"},"allowed":{"type":"boolean"},"remember":{"type":"boolean"}},"required":["plugin","runId","allowed"],"additionalProperties":false}, result: {"type":"object","properties":{},"required":[],"additionalProperties":false}, streaming: false, permissions: ["task:run"] },
  "pluginTask.pendingApprovals": { params: {"type":"object","properties":{"plugin":{"type":"string"},"runId":{"type":"string"}},"required":["plugin","runId"],"additionalProperties":false}, result: {"type":"object","properties":{"approvals":{"type":"array","items":{}}},"required":["approvals"],"additionalProperties":false}, streaming: false, permissions: ["task:read"] },
  "pluginTask.subscribe": { params: {"type":"object","properties":{"plugin":{"type":"string"},"runId":{"type":"string"}},"required":["plugin","runId"],"additionalProperties":false}, result: {"type":"object","properties":{"active":{"type":"boolean"},"subscription":{"type":"string"}},"required":["active"],"additionalProperties":false}, streaming: true, permissions: ["task:read"] },
  "pluginTask.list": { params: {"type":"object","properties":{"plugin":{"type":"string"}},"required":["plugin"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["task:read"] },
  "widgetState.set": { params: {"type":"object","properties":{"plugin":{"type":"string"},"surface":{"type":"string"},"sessionId":{"type":"string"},"key":{"type":"string"},"value":{}},"required":["key","value"],"additionalProperties":false}, result: {"type":"object","properties":{"ok":{"type":"boolean"},"bytes":{"type":"integer"}},"required":["ok","bytes"],"additionalProperties":false}, streaming: false, permissions: ["widget:state"] },
  "widgetState.get": { params: {"type":"object","properties":{"plugin":{"type":"string"},"surface":{"type":"string"},"sessionId":{"type":"string"},"key":{"type":"string"}},"required":["key"],"additionalProperties":false}, result: {"type":"object","properties":{"value":{},"updatedAt":{}},"required":["value","updatedAt"],"additionalProperties":false}, streaming: false, permissions: ["widget:state"] },
  "widgetState.delete": { params: {"type":"object","properties":{"plugin":{"type":"string"},"surface":{"type":"string"},"sessionId":{"type":"string"},"key":{"type":"string"}},"required":["key"],"additionalProperties":false}, result: {"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false}, streaming: false, permissions: ["widget:state"] },
  "widgetState.list": { params: {"type":"object","properties":{"plugin":{"type":"string"},"surface":{"type":"string"},"sessionId":{"type":"string"}},"required":[],"additionalProperties":false}, result: {"type":"object","properties":{"keys":{"type":"array","items":{"type":"object","properties":{"key":{"type":"string"},"surface":{"type":"string"},"sessionId":{"type":"string"},"bytes":{"type":"integer"},"updatedAt":{"type":"integer"}},"required":["key","surface","sessionId","bytes","updatedAt"],"additionalProperties":false}}},"required":["keys"],"additionalProperties":false}, streaming: false, permissions: ["widget:state"] },
  "agents.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["agents:read"] },
  "agents.scan": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["agents:read"] },
  "agents.create": { params: {"type":"object","properties":{"name":{"type":"string"},"description":{"type":"string"}},"required":["name","description"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["agents:write"] },
  "agents.export": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["agents:read"] },
  "agents.bindings": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["models:read"] },
  "agents.bindings.setActive": { params: {"type":"object","properties":{"agentName":{"type":"string"},"providerId":{"type":"string"},"variantId":{"type":"string"}},"required":["agentName","providerId","variantId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["models:write"] },
  "agents.bindings.setReasoningEffort": { params: {"type":"object","properties":{"agentName":{"type":"string"},"effort":{"type":"string"}},"required":["agentName","effort"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["models:write"] },
  "skills.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["skills:read"] },
  "skills.scan": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["skills:read"] },
  "skills.create": { params: {"type":"object","properties":{"name":{"type":"string"},"description":{"type":"string"},"command":{"type":"string"},"body":{"type":"string"}},"required":["name","description","body"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["skills:write"] },
  "skills.update": { params: {"type":"object","properties":{"name":{"type":"string"},"description":{"type":"string"},"command":{"type":"string"},"body":{"type":"string"}},"required":["name","body"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["skills:write"] },
  "skills.delete": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["skills:write"] },
  "skills.setAlwaysOn": { params: {"type":"object","properties":{"name":{"type":"string"},"alwaysOn":{"type":"boolean"}},"required":["name","alwaysOn"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["skills:write"] },
  "skills.usage": { params: {"type":"object","properties":{"limit":{"type":"integer"}},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["skills:read"] },
  "hooks.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["hooks:read"] },
  "hooks.read": { params: {"type":"object","properties":{"event":{"type":"string"},"name":{"type":"string"}},"required":["event","name"],"additionalProperties":false}, result: {"type":"object","properties":{"content":{"type":"string"}},"required":["content"],"additionalProperties":false}, streaming: false, permissions: ["hooks:read"] },
  "hooks.write": { params: {"type":"object","properties":{"event":{"type":"string"},"name":{"type":"string"},"content":{"type":"string"}},"required":["event","name","content"],"additionalProperties":false}, result: {"type":"object","properties":{},"required":[],"additionalProperties":false}, streaming: false, permissions: ["hooks:write"] },
  "hooks.delete": { params: {"type":"object","properties":{"event":{"type":"string"},"name":{"type":"string"}},"required":["event","name"],"additionalProperties":false}, result: {"type":"object","properties":{},"required":[],"additionalProperties":false}, streaming: false, permissions: ["hooks:write"] },
  "plugins.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["plugins:read"] },
  "plugins.install": { params: {"type":"object","properties":{"source":{"type":"string"},"sourceSubdir":{"type":"string"},"dryRun":{"type":"boolean"}},"required":["source"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["plugins:write"] },
  "plugins.uninstall": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["plugins:write"] },
  "plugins.update": { params: {"type":"object","properties":{"name":{"type":"string"},"dryRun":{"type":"boolean"}},"required":["name"],"additionalProperties":false}, result: {"type":"object","properties":{"plugin":{},"oldSha":{},"newSha":{},"changes":{"type":"array","items":{}}},"required":["plugin","changes"],"additionalProperties":false}, streaming: false, permissions: ["plugins:write"] },
  "plugins.trust.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["plugins:read"] },
  "plugins.trust.add": { params: {"type":"object","properties":{"publicKey":{"type":"string"},"label":{"type":"string"}},"required":["publicKey"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["plugins:write"] },
  "plugins.trust.remove": { params: {"type":"object","properties":{"publicKey":{"type":"string"}},"required":["publicKey"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["plugins:write"] },
  "plugins.marketplaceAdd": { params: {"type":"object","properties":{"url":{"type":"string"}},"required":["url"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["plugins:write"] },
  "plugins.marketplaceRefresh": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["plugins:write"] },
  "plugins.marketplaceList": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["plugins:read"] },
  "plugins.marketplaceRemove": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["plugins:write"] },
  "plugins.marketplaceInstall": { params: {"type":"object","properties":{"marketplace":{"type":"string"},"plugin":{"type":"string"}},"required":["marketplace","plugin"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["plugins:write"] },
  "models.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["models:read"] },
  "models.providers.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["models:read"] },
  "models.add": { params: {"type":"object","properties":{"id":{"type":"string"},"name":{"type":"string"},"modelType":{"type":"string"},"providerType":{"type":"string"},"baseUrl":{"type":"string"},"apiKey":{"type":"string"},"modelPath":{"type":"string"},"defaultModel":{"type":"string"},"variants":{"type":"array","items":{}},"concurrency":{"type":"integer"},"maxTokens":{"type":"integer"},"contextWindow":{"type":"integer"},"temperature":{"type":"number"},"apiFormat":{"type":"string"},"reasoningEffort":{"type":"string"},"modelLabel":{"type":"string"},"supportsVision":{"type":"boolean"}},"required":["id","name","modelType","providerType","defaultModel"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["models:write"] },
  "models.remove": { params: {"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["models:write"] },
  "configurableProviders.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["models:read"] },
  "subagents.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["agents:read"] },
  "subagents.set": { params: {"type":"object","properties":{"name":{"type":"string"},"enabled":{"type":"boolean"},"model":{"type":"string"}},"required":["name","enabled"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["agents:write"] },
  "credentials.describe": { params: {"type":"object","properties":{"key":{"type":"string"}},"required":["key"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["credentials:read"] },
  "credentials.read": { params: {"type":"object","properties":{"key":{"type":"string"}},"required":["key"],"additionalProperties":false}, result: {"type":"string"}, streaming: false, permissions: ["credentials:read"] },
  "credentials.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["credentials:read"] },
  "credentials.setApiKey": { params: {"type":"object","properties":{"key":{"type":"string"},"value":{"type":"string"}},"required":["key","value"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["credentials:write"] },
  "credentials.unset": { params: {"type":"object","properties":{"key":{"type":"string"}},"required":["key"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["credentials:write"] },
  "memory.list": { params: {"type":"object","properties":{"projectId":{"type":"string"}},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["memory:read"] },
  "memory.recall": { params: {"type":"object","properties":{"projectId":{"type":"string"},"query":{"type":"string"}},"required":["query"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["memory:read"] },
  "memory.upsert": { params: {"type":"object","properties":{"projectId":{"type":"string"},"name":{"type":"string"},"description":{"type":"string"},"body":{"type":"string"}},"required":["name","description","body"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["memory:write"] },
  "memory.delete": { params: {"type":"object","properties":{"projectId":{"type":"string"},"name":{"type":"string"}},"required":["projectId","name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["memory:write"] },
  "memory.clear": { params: {"type":"object","properties":{"projectId":{"type":"string"}},"required":["projectId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["memory:write"] },
  "memory.ingest": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["memory:write"] },
  "memory.status": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["memory:read"] },
  "memory.export": { params: {"type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["memory:write"] },
  "mcp.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["mcp:read"] },
  "mcp.add": { params: {"type":"object","properties":{"name":{"type":"string"},"transport":{"type":"string"},"command":{"type":"string"},"args":{"type":"array","items":{"type":"string"}},"env":{},"url":{"type":"string"},"oauth":{}},"required":["name","transport"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["mcp:write"] },
  "mcp.remove": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["mcp:write"] },
  "mcp.refresh": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["mcp:write"] },
  "mcp.oauth.connect": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["mcp:write"] },
  "mcp.oauth.disconnect": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["mcp:write"] },
  "mcp.testServer": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["mcp:read"] },
  "mcp.testTool": { params: {"type":"object","properties":{"name":{"type":"string"},"toolName":{"type":"string"}},"required":["name","toolName"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["mcp:read"] },
  "scheduled.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["scheduled:read"] },
  "scheduled.add": { params: {"type":"object","properties":{"name":{"type":"string"},"mode":{},"prompt":{"type":"string"},"model":{"type":"string"},"agent":{"type":"string"},"workspace":{"type":"string"},"enabled":{"type":"boolean"},"startDate":{"type":"string"},"endDate":{"type":"string"},"skills":{"type":"array","items":{"type":"string"}}},"required":["name","mode","prompt"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["scheduled:write"] },
  "scheduled.update": { params: {"type":"object","properties":{"name":{"type":"string"},"mode":{},"prompt":{"type":"string"},"model":{"type":"string"},"agent":{"type":"string"},"workspace":{"type":"string"},"enabled":{"type":"boolean"},"startDate":{"type":"string"},"endDate":{"type":"string"},"skills":{"type":"array","items":{"type":"string"}}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["scheduled:write"] },
  "scheduled.remove": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["scheduled:write"] },
  "scheduled.runNow": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["scheduled:write"] },
  "jobs.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["jobs:read"] },
  "jobs.taskRuns": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["jobs:read"] },
  "jobs.taskRun.history": { params: {"type":"object","properties":{"name":{"type":"string"}},"required":["name"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["jobs:read"] },
  "market.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["market:read"] },
  "workspace.instructions": { params: {"type":"object","properties":{"workspaceId":{"type":"string"}},"required":["workspaceId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:read"] },
  "workspace.diff": { params: {"type":"object","properties":{"cwd":{"type":"string"}},"required":["cwd"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:read"] },
  "workspace.diffStat": { params: {"type":"object","properties":{"cwd":{"type":"string"}},"required":["cwd"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:read"] },
  "workspace.worktreeStatus": { params: {"type":"object","properties":{"cwd":{"type":"string"}},"required":["cwd"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:read"] },
  "project.agents.init": { params: {"type":"object","properties":{"cwd":{"type":"string"}},"required":["cwd"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["project:write"] },
  "review.start": { params: {"type":"object","properties":{"files":{"type":"array","items":{"type":"string"}},"dimensions":{"type":"array","items":{"type":"string"}}},"required":["files"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["review:start"] },
  "attachments.admit": { params: {"type":"object","properties":{"images":{"type":"array","items":{}}},"required":["images"],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["attachments:write"] },
  "attachments.read": { params: {"type":"object","properties":{"id":{"type":"string"}},"required":["id"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["attachments:read"] },
  "feedback.record": { params: {"type":"object","properties":{"sessionId":{"type":"string"},"kind":{"type":"string"},"comment":{"type":"string"}},"required":["sessionId","kind"],"additionalProperties":false}, result: {"type":"object","properties":{"ok":{"type":"boolean"}},"required":[],"additionalProperties":false}, streaming: false, permissions: ["session:write"] },
  "fs.suggest": { params: {"type":"object","properties":{"workspaceId":{"type":"string"},"prefix":{"type":"string"}},"required":["workspaceId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:read"] },
  "workspaces.list": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {"type":"array","items":{}}, streaming: false, permissions: ["workspaces:read"] },
  "workspaces.create": { params: {"type":"object","properties":{"path":{"type":"string"}},"required":["path"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:write"] },
  "workspaces.rename": { params: {"type":"object","properties":{"workspaceId":{"type":"string"},"title":{"type":"string"}},"required":["workspaceId","title"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:write"] },
  "workspaces.active": { params: {"type":"object","properties":{"agent":{"type":"string"}},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:read"] },
  "workspaces.delete": { params: {"type":"object","properties":{"workspaceId":{"type":"string"}},"required":["workspaceId"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:write"] },
  "workspaces.pin": { params: {"type":"object","properties":{"workspaceId":{"type":"string"},"pinned":{"type":"boolean"}},"required":["workspaceId","pinned"],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:write"] },
  "workspaces.activate": { params: {"type":"object","properties":{"workspaceId":{"type":"string"},"agent":{"type":"string"}},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: ["workspaces:write"] },
  "protocol.info": { params: {"type":"object","properties":{},"required":[],"additionalProperties":false}, result: {}, streaming: false, permissions: [] },
};

export interface ProtocolClientMethods {
  sessionList(params: { workspaceId?: string; origin?: string }): Promise<unknown[]>;
  sessionMessages(params: { sessionId: string; limit?: number; before?: number }): Promise<unknown>;
  sessionArchiveMessages(params: { sessionId: string }): Promise<unknown>;
  sessionFork(params: { sourceId: string; beforeMsgId: number; task: string }): Promise<unknown>;
  sessionDelete(params: { sessionId: string }): Promise<unknown>;
  sessionRename(params: { sessionId: string; title?: string }): Promise<unknown>;
  sessionArchive(params: { sessionId: string }): Promise<unknown>;
  sessionUnarchive(params: { sessionId: string }): Promise<unknown>;
  sessionAttachWorkspace(params: { sessionId: string; workspaceId: string }): Promise<unknown>;
  sessionListArchived(params: {  }): Promise<unknown[]>;
  sessionExecute(params: { task: string; sessionId?: string; executionMode?: string; agent?: string; isolation?: boolean; agentPreset?: string; permissionPreset?: string; clientRequestId?: string; origin?: string }): Promise<{ subscription: string }>;
  sessionCancel(params: { sessionId: string }): Promise<unknown>;
  sessionSteer(params: { sessionId: string; task: string }): Promise<unknown>;
  sessionQueueList(params: { sessionId: string }): Promise<{ id?: string; text?: string }[]>;
  sessionQueueAdd(params: { sessionId: string; text: string }): Promise<{ id: string }>;
  sessionQueueUpdate(params: { sessionId: string; messageId: string; text: string }): Promise<{ updated: boolean }>;
  sessionQueueRemove(params: { sessionId: string; messageId: string }): Promise<{ removed: boolean }>;
  sessionQueueFlush(params: { sessionId: string }): Promise<{ flushed: boolean }>;
  sessionQueueFlushNow(params: { sessionId: string }): Promise<{ flushed: boolean }>;
  terminalList(params: {  }): Promise<unknown>;
  terminalKill(params: { id: string }): Promise<unknown>;
  doctorRun(params: {  }): Promise<unknown>;
  reviewRun(params: { target: unknown; dimensions?: unknown; cwd?: string }): Promise<unknown>;
  goalSet(params: { sessionId: string; objective: string; tokenBudget?: number }): Promise<unknown>;
  goalGet(params: { sessionId: string }): Promise<unknown>;
  goalClear(params: { sessionId: string }): Promise<unknown>;
  sessionSetExecutionMode(params: { mode: string }): Promise<unknown>;
  sessionGetExecutionMode(params: { sessionId?: string }): Promise<unknown>;
  sessionSetApprovalMode(params: { sessionId: string; mode: string }): Promise<unknown>;
  sessionSetPermissionPreset(params: { sessionId: string; preset: string }): Promise<unknown>;
  sessionGetPermission(params: { sessionId: string }): Promise<unknown>;
  settingsGet(params: {  }): Promise<unknown>;
  settingsUpdate(params: { patch: {  } }): Promise<unknown>;
  sessionConfirmPlan(params: { sessionId: string }): Promise<unknown>;
  sessionSearch(params: { query: string; limit?: number }): Promise<unknown>;
  sessionsRunning(params: {  }): Promise<string[]>;
  sessionWaitTurn(params: { sessionId: string; timeoutMs?: number }): Promise<{ ended: boolean; reason: string }>;
  sessionTimeline(params: { sessionId: string }): Promise<unknown[]>;
  sessionTrace(params: { sessionId: string }): Promise<unknown>;
  sessionArchiveTrace(params: { sessionId: string }): Promise<unknown>;
  sessionCompact(params: { sessionId: string; keepRecent?: number }): Promise<unknown>;
  sessionUsage(params: { sessionId: string }): Promise<unknown>;
  sessionExport(params: { sessionId: string; cwd?: string }): Promise<unknown>;
  approvalRespond(params: { sessionId: string; allowed: boolean; remember?: boolean }): Promise<unknown>;
  approvalPendingState(params: { sessionId: string }): Promise<unknown>;
  planReviewDecision(params: { sessionId: string; requestId?: string; approved: boolean; feedback?: string; preset?: string }): Promise<unknown>;
  interactionRespond(params: { sessionId: string; questionId: string; answer: string }): Promise<unknown>;
  lanState(params: {  }): Promise<unknown>;
  lanMessages(params: { peerId: string; sinceId?: number }): Promise<unknown>;
  lanSend(params: { peerId: string; kind: string; text?: string; imageBase64?: string; mime?: string }): Promise<unknown>;
  lanAttachment(params: { id: string }): Promise<unknown>;
  lanMarkRead(params: { peerId: string }): Promise<unknown>;
  approvalListRules(params: { sessionId: string }): Promise<unknown>;
  approvalRevokeRule(params: { sessionId: string; ruleId: string }): Promise<unknown>;
  agentPresetsList(params: {  }): Promise<{ presets: { id: string; agent: string; name: string; description: string; source: string; broken?: string; isDefault: boolean }[]; default: string }>;
  toolsList(params: {  }): Promise<unknown[]>;
  toolsCall(params: { name: string; arguments?: unknown; sessionId?: string; timeoutMs?: number }): Promise<{ ok: boolean; value?: unknown; content: unknown[]; meta?: unknown; error?: unknown }>;
  pluginTaskRun(params: { plugin: string; task: string; runId?: string; permissionPreset?: string; agent?: string; agentPreset?: string; clientRequestId?: string }): Promise<{ runId: string; subscription?: string; queued: boolean; queuePosition?: number; queueId?: string }>;
  pluginTaskProxyFetch(params: { plugin: string; url: string; method?: string; headers?: unknown; body?: string; timeoutMs?: number; downloadTo?: string; maxBytes?: number }): Promise<unknown>;
  pluginTaskNetPolicy(params: { plugin: string; enabled?: boolean }): Promise<{ plugin: string; enabled: boolean }>;
  pluginTaskWait(params: { plugin: string; runId: string; timeoutMs?: number }): Promise<{ ended: boolean; reason: string; finalAssistant?: unknown }>;
  pluginTaskMessages(params: { plugin: string; runId: string; limit?: number; before?: number }): Promise<{ messages: unknown[]; total: number; hasMore: boolean }>;
  pluginTaskCancel(params: { plugin: string; runId: string }): Promise<{ cancelled: boolean; cancelledQueued: number }>;
  pluginTaskApprove(params: { plugin: string; runId: string; allowed: boolean; remember?: boolean }): Promise<{  }>;
  pluginTaskPendingApprovals(params: { plugin: string; runId: string }): Promise<{ approvals: unknown[] }>;
  pluginTaskSubscribe(params: { plugin: string; runId: string }): Promise<{ active: boolean; subscription?: string }>;
  pluginTaskList(params: { plugin: string }): Promise<unknown[]>;
  widgetStateSet(params: { plugin?: string; surface?: string; sessionId?: string; key: string; value: unknown }): Promise<{ ok: boolean; bytes: number }>;
  widgetStateGet(params: { plugin?: string; surface?: string; sessionId?: string; key: string }): Promise<{ value: unknown; updatedAt: unknown }>;
  widgetStateDelete(params: { plugin?: string; surface?: string; sessionId?: string; key: string }): Promise<{ ok: boolean }>;
  widgetStateList(params: { plugin?: string; surface?: string; sessionId?: string }): Promise<{ keys: { key: string; surface: string; sessionId: string; bytes: number; updatedAt: number }[] }>;
  agentsList(params: {  }): Promise<unknown[]>;
  agentsScan(params: {  }): Promise<unknown[]>;
  agentsCreate(params: { name: string; description: string }): Promise<unknown>;
  agentsExport(params: { name: string }): Promise<unknown>;
  agentsBindings(params: {  }): Promise<unknown[]>;
  agentsBindingsSetActive(params: { agentName: string; providerId: string; variantId: string }): Promise<unknown>;
  agentsBindingsSetReasoningEffort(params: { agentName: string; effort: string }): Promise<unknown>;
  skillsList(params: {  }): Promise<unknown[]>;
  skillsScan(params: {  }): Promise<unknown[]>;
  skillsCreate(params: { name: string; description: string; command?: string; body: string }): Promise<unknown[]>;
  skillsUpdate(params: { name: string; description?: string; command?: string; body: string }): Promise<unknown[]>;
  skillsDelete(params: { name: string }): Promise<unknown>;
  skillsSetAlwaysOn(params: { name: string; alwaysOn: boolean }): Promise<unknown[]>;
  skillsUsage(params: { limit?: number }): Promise<unknown[]>;
  hooksList(params: {  }): Promise<unknown[]>;
  hooksRead(params: { event: string; name: string }): Promise<{ content: string }>;
  hooksWrite(params: { event: string; name: string; content: string }): Promise<{  }>;
  hooksDelete(params: { event: string; name: string }): Promise<{  }>;
  pluginsList(params: {  }): Promise<unknown[]>;
  pluginsInstall(params: { source: string; sourceSubdir?: string; dryRun?: boolean }): Promise<unknown>;
  pluginsUninstall(params: { name: string }): Promise<unknown[]>;
  pluginsUpdate(params: { name: string; dryRun?: boolean }): Promise<{ plugin: unknown; oldSha?: unknown; newSha?: unknown; changes: unknown[] }>;
  pluginsTrustList(params: {  }): Promise<unknown[]>;
  pluginsTrustAdd(params: { publicKey: string; label?: string }): Promise<unknown[]>;
  pluginsTrustRemove(params: { publicKey: string }): Promise<unknown[]>;
  pluginsMarketplaceAdd(params: { url: string }): Promise<unknown>;
  pluginsMarketplaceRefresh(params: { name: string }): Promise<unknown>;
  pluginsMarketplaceList(params: {  }): Promise<unknown[]>;
  pluginsMarketplaceRemove(params: { name: string }): Promise<unknown[]>;
  pluginsMarketplaceInstall(params: { marketplace: string; plugin: string }): Promise<unknown>;
  modelsList(params: {  }): Promise<unknown[]>;
  modelsProvidersList(params: {  }): Promise<unknown[]>;
  modelsAdd(params: { id: string; name: string; modelType: string; providerType: string; baseUrl?: string; apiKey?: string; modelPath?: string; defaultModel: string; variants?: unknown[]; concurrency?: number; maxTokens?: number; contextWindow?: number; temperature?: number; apiFormat?: string; reasoningEffort?: string; modelLabel?: string; supportsVision?: boolean }): Promise<unknown>;
  modelsRemove(params: { id: string }): Promise<unknown>;
  configurableProvidersList(params: {  }): Promise<unknown[]>;
  subagentsList(params: {  }): Promise<unknown[]>;
  subagentsSet(params: { name: string; enabled: boolean; model?: string }): Promise<unknown>;
  credentialsDescribe(params: { key: string }): Promise<unknown>;
  credentialsRead(params: { key: string }): Promise<string>;
  credentialsList(params: {  }): Promise<unknown[]>;
  credentialsSetApiKey(params: { key: string; value: string }): Promise<unknown>;
  credentialsUnset(params: { key: string }): Promise<unknown>;
  memoryList(params: { projectId?: string }): Promise<unknown[]>;
  memoryRecall(params: { projectId?: string; query: string }): Promise<unknown[]>;
  memoryUpsert(params: { projectId?: string; name: string; description: string; body: string }): Promise<unknown>;
  memoryDelete(params: { projectId: string; name: string }): Promise<unknown>;
  memoryClear(params: { projectId: string }): Promise<unknown>;
  memoryIngest(params: {  }): Promise<unknown>;
  memoryStatus(params: {  }): Promise<unknown>;
  memoryExport(params: { path: string }): Promise<unknown>;
  mcpList(params: {  }): Promise<unknown[]>;
  mcpAdd(params: { name: string; transport: string; command?: string; args?: string[]; env?: unknown; url?: string; oauth?: unknown }): Promise<unknown>;
  mcpRemove(params: { name: string }): Promise<unknown>;
  mcpRefresh(params: { name?: string }): Promise<unknown>;
  mcpOauthConnect(params: { name: string }): Promise<unknown>;
  mcpOauthDisconnect(params: { name: string }): Promise<unknown>;
  mcpTestServer(params: { name: string }): Promise<unknown>;
  mcpTestTool(params: { name: string; toolName: string }): Promise<unknown>;
  scheduledList(params: {  }): Promise<unknown[]>;
  scheduledAdd(params: { name: string; mode: unknown; prompt: string; model?: string; agent?: string; workspace?: string; enabled?: boolean; startDate?: string; endDate?: string; skills?: string[] }): Promise<unknown>;
  scheduledUpdate(params: { name: string; mode?: unknown; prompt?: string; model?: string; agent?: string; workspace?: string; enabled?: boolean; startDate?: string; endDate?: string; skills?: string[] }): Promise<unknown>;
  scheduledRemove(params: { name: string }): Promise<unknown>;
  scheduledRunNow(params: { name: string }): Promise<unknown>;
  jobsList(params: {  }): Promise<unknown[]>;
  jobsTaskRuns(params: {  }): Promise<unknown[]>;
  jobsTaskRunHistory(params: { name: string }): Promise<unknown[]>;
  marketList(params: {  }): Promise<unknown[]>;
  workspaceInstructions(params: { workspaceId: string }): Promise<unknown>;
  workspaceDiff(params: { cwd: string }): Promise<unknown>;
  workspaceDiffStat(params: { cwd: string }): Promise<unknown>;
  workspaceWorktreeStatus(params: { cwd: string }): Promise<unknown>;
  projectAgentsInit(params: { cwd: string }): Promise<unknown>;
  reviewStart(params: { files: string[]; dimensions?: string[] }): Promise<unknown>;
  attachmentsAdmit(params: { images: unknown[] }): Promise<unknown[]>;
  attachmentsRead(params: { id: string }): Promise<unknown>;
  feedbackRecord(params: { sessionId: string; kind: string; comment?: string }): Promise<{ ok?: boolean }>;
  fsSuggest(params: { workspaceId: string; prefix?: string }): Promise<unknown>;
  workspacesList(params: {  }): Promise<unknown[]>;
  workspacesCreate(params: { path: string }): Promise<unknown>;
  workspacesRename(params: { workspaceId: string; title: string }): Promise<unknown>;
  workspacesActive(params: { agent?: string }): Promise<unknown>;
  workspacesDelete(params: { workspaceId: string }): Promise<unknown>;
  workspacesPin(params: { workspaceId: string; pinned: boolean }): Promise<unknown>;
  workspacesActivate(params: { workspaceId?: string; agent?: string }): Promise<unknown>;
  protocolInfo(params: {  }): Promise<unknown>;
}
