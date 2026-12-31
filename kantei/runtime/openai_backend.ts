import {
  Agent,
  Runner,
  MemorySession,
  OpenAIProvider,
  MaxTurnsExceededError,
  tool,
  setTracingDisabled,
  type AgentInputItem,
} from '@openai/agents';
import { z } from 'zod';
import {
  createClient,
  type BackendContext,
  type BackendRunResult,
  type OpenAIProviderConfig,
  type StartMessage,
} from './provider.ts';
import { ReviewContext } from './context.ts';
import { executeJavaScript } from './sandbox.ts';

// The Agents SDK's portable message types do not include developer.
// Use its provider-native item for the Responses API role.
function developer(content: string): AgentInputItem {
  return { type: 'unknown', providerData: { type: 'message', role: 'developer', content } };
}

export async function runOpenAIBackend(
  start: StartMessage,
  config: OpenAIProviderConfig,
  ctx: BackendContext,
): Promise<BackendRunResult> {
  setTracingDisabled(true);
  const { client, getTurnState } = createClient(config, start.cache_key);
  const session = new MemorySession();
  const context = new ReviewContext();
  const hasTools = start.tools.length > 0;
  const maxSteps = Math.max(1, start.max_steps);
  const finalPrompt = developer(start.final_prompt);
  let calls = 0;
  let step = 0;
  let budgetExhausted = false;
  let prefixReady = false;

  const execTool = tool({
    name: 'exec',
    description: start.exec_description,
    parameters: z.object({ code: z.string() }),
    errorFunction: (_context, error) => ctx.sanitize(error instanceof Error ? error.message : error),
    execute: async ({ code }) => {
      // The reserved answer turn may consume the last lookup, not run another.
      if (step > maxSteps) return start.final_prompt;
      const result = await executeJavaScript(
        code,
        start.tools.map(t => t.name),
        async (name, args, signal) => {
          calls++;
          return ctx.rpc('tool', { name, args, step }, signal);
        },
        ctx.signal,
      );
      context.record(code, result);
      return result;
    },
  });

  const makeAgent = (withTools: boolean) =>
    new Agent({
      name: 'kantei',
      model: config.model,
      instructions: start.instructions,
      tools: hasTools ? [execTool] : [],
      modelSettings: {
        store: false,
        parallelToolCalls: false,
        ...(!withTools && hasTools ? { toolChoice: 'none' as const } : {}),
        reasoning: config.thinking_effort
          ? { effort: config.thinking_effort as any, summary: 'auto' }
          : undefined,
        providerData: {
          // Constrain generation but keep the original text for Rust's
          // validation and diagnostics, even on nonconforming endpoints.
          text: { format: {
            type: 'json_schema', name: 'kantei', strict: true, schema: start.response_schema,
          } },
          ...(start.cache_key ? { prompt_cache_key: start.cache_key } : {}),
          ...(config.service_tier ? { service_tier: config.service_tier } : {}),
        },
      },
    });

  const runner = new Runner({
    modelProvider: new OpenAIProvider({ openAIClient: client }),
    tracingDisabled: true,
  });

  async function generate(input: AgentInputItem[], withTools: boolean): Promise<string> {
    try {
      const result = await runner.run(makeAgent(withTools), input, {
        session,
        stream: true,
        maxTurns: withTools ? maxSteps - step : 1,
        signal: ctx.signal,
        callModelInputFilter: async ({ modelData }) => {
          context.beforeTurn();
          step++;
          return modelData;
        },
      });
      for await (const event of result) {
        if (event.type !== 'raw_model_stream_event') continue;
        // Once decoding starts, peers can reuse the prefix and routing
        // hint without waiting for the rest of this reviewer's tool loop.
        if (!prefixReady && (
          (event.data.type === 'model' && event.data.event?.type === 'response.output_item.added') ||
          event.data.type === 'output_text_delta' || event.data.type === 'response_done'
        )) {
          prefixReady = true;
          ctx.emit({ type: 'prefix_ready', turn_state: getTurnState() || undefined });
        }
        if (event.data.type === 'response_done') {
          const usage = event.data.response.usage;
          if (usage) context.observe(usage.inputTokens, usage.outputTokens);
          ctx.emit({ type: 'usage', step, usage });
        }
      }
      await result.completed;
      return typeof result.finalOutput === 'string' ? result.finalOutput : JSON.stringify(result.finalOutput);
    } catch (error) {
      if (!(error instanceof MaxTurnsExceededError) || !error.state || !hasTools || budgetExhausted) throw error;
      // Preserve the exact prefix (including the final instruction) in
      // the SDK history. A per-request filter would lose that instruction
      // if a nonconforming endpoint asked for another tool anyway.
      budgetExhausted = !withTools;
      await session.clearSession();
      await session.addItems(error.state.history);
      return generate([finalPrompt], false);
    }
  }

  // Keep the pinned evidence identical across reviewers. Append the task
  // and trusted role once, not on every tool turn.
  const initial: AgentInputItem[] = [{ type: 'message', role: 'user', content: start.user_input }];
  if (start.stage_input) initial.push({ type: 'message', role: 'user', content: start.stage_input });
  if (start.role_instructions) initial.push(developer(start.role_instructions));
  let text: string;
  try {
    text = await generate(initial, hasTools);
  } catch (error) {
    const remaining = Math.max(0, maxSteps - step);
    const handoff = context.recover(error, remaining, ctx);
    await session.clearSession();
    const fresh: AgentInputItem[] = [...initial, { type: 'message', role: 'user', content: handoff }];
    if (!remaining) fresh.push(finalPrompt);
    text = await generate(fresh, remaining > 0);
  }
  const turnState = getTurnState();
  return {
    text,
    tool_calls: calls,
    steps: step,
    budget_exhausted: budgetExhausted,
    ...(turnState ? { turn_state: turnState } : {}),
  };
}
