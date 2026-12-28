# Extension Runtime

Choose the extension point by the decision the application needs to make. The [Session runtime](module-contracts.md) owns admission, scheduling, dispatch, recovery and cleanup for every host.

| What changes | Where it belongs |
|---|---|
| What an Agent does next or which proposed batches it accepts | A [Harness](../reference/sdk.md#choose-the-next-action) supplied by Agent address when opening the Session |
| Which prepared operations are allowed, denied or sent for approval | The host's [`ToolAuthorizer` and permission mode](../how-it-works/permissions.md) |
| Which model transport or additional tools are available | [`ModelAdapter` and `ToolAdapter`](../reference/sdk.md#host-adapters) registered by the host |
| How to perform a reusable procedure | A [Skill](../reference/skill-format.md) selected by the Agent |
| When to deliver an external event or activate queued work | The [host application](host-apps.md) using Session inputs and explicit advancement |

## Skills inside packages

[Packages](../reference/package-format.md) contribute Skill directories only. With [package discovery](../reference/config.md#plugin) enabled, the Skill registry includes them in the same catalog as standalone Skills. Loading instructions leaves the Agent's tools and authority unchanged.

A host can combine these extension points. For example, a review Harness can decline a mixed read/write batch while the host independently restricts the paths a submitted read can access. See the [public SDK example](../reference/sdk.md#review-an-entire-tool-batch).
