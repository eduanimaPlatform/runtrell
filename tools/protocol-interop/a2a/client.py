# SPDX-License-Identifier: Apache-2.0
"""Exercise the Runtrell text endpoint through the official A2A 1.0 SDK."""

import asyncio
import json
import sys
from contextlib import aclosing
from importlib.metadata import version

import httpx
from a2a.client import A2ACardResolver, ClientConfig, create_client
from a2a.types import (
    GetTaskRequest,
    Message,
    Part,
    Role,
    SendMessageRequest,
    SubscribeToTaskRequest,
    TaskState,
)


async def main(base_url):
    assert version("a2a-sdk") == "1.0.3"
    async with httpx.AsyncClient(
        headers={"Authorization": "Bearer interop-caller"}, timeout=8, trust_env=False
    ) as http:
        card = await A2ACardResolver(http, base_url).get_agent_card()
        (interface,) = card.supported_interfaces
        assert interface.protocol_version == "1.0"
        assert interface.protocol_binding == "JSONRPC"
        assert interface.url == base_url + "/a2a"
        request = SendMessageRequest(
            message=Message(
                message_id="interop-text",
                role=Role.ROLE_USER,
                parts=[Part(text="Summarize this note.")],
            )
        )
        config = ClientConfig(httpx_client=http, streaming=False, polling=True)
        polling = await create_client(card, config)
        (submission,) = [event async for event in polling.send_message(request)]
        assert submission.HasField("task")
        task = submission.task
        assert task.id and task.context_id
        assert task.status.state == TaskState.TASK_STATE_SUBMITTED

        streaming = await create_client(card, ClientConfig(httpx_client=http))
        async with aclosing(streaming.send_message(request)) as events:
            first = await anext(events)
            assert first.task == task
            # Subscribe again while the original subscriber pauses at its snapshot.
            async with aclosing(
                streaming.subscribe(SubscribeToTaskRequest(id=task.id))
            ) as resumed:
                assert (await anext(resumed)).task == task
                print(task.id, flush=True)
                updates = [event async for event in resumed]
            delayed_updates = [event async for event in events]

        (update,) = [
            event.artifact_update
            for event in updates
            if event.HasField("artifact_update")
        ]
        assert update.task_id == task.id
        assert update.last_chunk
        (part,) = update.artifact.parts
        assert json.loads(part.text) == {"decision": "answered"}

        last = updates[-1].status_update
        assert last.task_id == task.id
        assert last.status.state == TaskState.TASK_STATE_COMPLETED
        assert [
            event.artifact_update
            for event in delayed_updates
            if event.HasField("artifact_update")
        ] == [update]
        assert delayed_updates[-1].status_update == last
        committed = await polling.get_task(GetTaskRequest(id=task.id))
        assert committed.status.state == TaskState.TASK_STATE_COMPLETED
        assert list(committed.artifacts) == [update.artifact]
        (replayed,) = [event async for event in streaming.send_message(request)]
        assert replayed.task == committed


if __name__ == "__main__":
    asyncio.run(main(sys.argv[1]))
