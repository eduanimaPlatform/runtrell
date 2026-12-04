// SPDX-License-Identifier: Apache-2.0
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { once } = require('node:events');
const { test } = require('node:test');
const { DebugClient } = require(process.argv[2]);

class StdioDebugClient extends DebugClient {
    constructor(adapter) {
        super('', '', 'runtrell');
        this.connect(adapter.stdout, adapter.stdin);
    }
}

test('dap_microsoft_debug_client_read_only_launch', { timeout: 15_000 }, async (t) => {
    const adapter = spawn(process.argv[3], [], { stdio: ['pipe', 'pipe', 'inherit'], env: {} });
    t.after(() => {
        if (adapter.exitCode === null && adapter.signalCode === null) adapter.kill();
    });
    const client = new StdioDebugClient(adapter);
    await once(adapter, 'spawn');
    const exited = once(adapter, 'exit');

    const stopped = client.waitForEvent('stopped');
    const configured = client.waitForEvent('initialized').then(async (initialized) => {
        await client.setExceptionBreakpointsRequest({ filters: [] });
        const configuration = await client.configurationDoneRequest({});
        return { initialized, configuration };
    });
    const launched = client.launch({ noDebug: false });
    const [stop, { initialized, configuration }, launch] = await Promise.all([
        stopped, configured, launched,
    ]);
    assert.ok(initialized.seq < configuration.seq, 'configuration follows initialized');
    assert.ok(configuration.seq < launch.seq, 'launch completes after configuration');
    assert.ok(launch.seq < stop.seq, 'the first stopped event follows launch');
    assert.equal(stop.body.reason, 'entry');

    const threadId = stop.body.threadId;
    const threads = await client.threadsRequest();
    assert.equal(threads.body.threads[0].id, threadId);
    const stack = await client.stackTraceRequest({ threadId });
    const frameId = stack.body.stackFrames[0].id;
    const scopes = await client.scopesRequest({ frameId });
    assert.equal(scopes.body.scopes[0].name, 'Observations');
    const variablesReference = scopes.body.scopes[0].variablesReference;
    const variables = await client.variablesRequest({ variablesReference });
    assert.deepEqual(variables.body.variables, [
        { name: 'Operations observed', value: '0', variablesReference: 0 },
    ]);
    const unavailable = /Request unavailable in the current session state/;
    await assert.rejects(client.setVariableRequest({
        variablesReference, name: 'Operations observed', value: '999',
    }), unavailable);

    const [stepped] = await Promise.all([
        client.waitForEvent('stopped'),
        client.nextRequest({ threadId }),
    ]);
    assert.equal(stepped.body.reason, 'step');
    await assert.rejects(client.variablesRequest({ variablesReference }), unavailable);

    await Promise.all([
        client.waitForEvent('terminated'),
        client.continueRequest({ threadId }),
    ]);
    await client.disconnectRequest({});
    assert.deepEqual(await exited, [0, null]);
});
