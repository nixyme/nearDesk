// Presentation only. Runtime names remain stable for installed services and pairing.
const nearDeskDisplayName = 'NearDesk MCP';

String displayNameForApp(String identity) =>
    identity == 'NearDesk' ? nearDeskDisplayName : identity;
