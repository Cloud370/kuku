(function install(tools, methods, encode, decode, lineLimit, textLimit) {
    // Error.message normally disappears when the script returns allSettled() as JSON.
    function failure(tool, message, facts, status = "error") {
        const error = new Error(`${tool}: ${message}`);
        Object.defineProperty(error, "message", {enumerable: true});
        error.tool = tool;
        error.status = status;
        for (const key of ["path", "reason_code", "commit_state", "content_hash_after", "program",
                           "termination", "signal", "output_ref", "capture_complete", "data", "hint"]) {
            if (facts?.[key] !== undefined) error[key] = facts[key];
        }
        return error;
    }

    for (const {name} of methods) {
        const call = tools[name];
        tools[name] = async (args = {}) => {
            let reply;
            try {
                reply = await call(args);
            } catch (error) {
                throw failure(name, error.message);
            }
            const {status, result, truncated, error} = reply;
            if (status !== "ok") throw failure(name, error || status, result, status);
            if (name === "read_file" || name === "read_output") {
                return {...result, truncated};
            }
            return result;
        };
    }
    tools.methods = Object.freeze(methods);
    const read = tools.read_output;
    const readSchema = methods.find(({name}) => name === "read_output")?.input_schema;
    const defaultLimit = readSchema?.properties?.limit?.default;

    function withReaders(value, text, lines) {
        return Object.freeze(Object.defineProperties(value, {
            text: {value: text},
            json: {value: async (...args) => {
                // Capture the caller before the first await loses the script stack.
                const failure = new SyntaxError();
                const raw = await text(...args);
                try {
                    return JSON.parse(raw);
                } catch (error) {
                    if (!(error instanceof SyntaxError)) throw error;
                    const source = value.path ?? value.output_id ?? value.output_ref?.id;
                    const stream = value.stream ?? args[0];
                    failure.message = `Invalid JSON in ${source ?? "output"}${stream ? " (" + stream + ")" : ""}: ${error.message}`;
                    throw failure;
                }
            }},
            lines: {value: lines},
        }));
    }

    // Share requests on a single handle, retaining pages only for small inputs.
    function boundedPages(size, page) {
        const cache = new Map();
        return args => {
            const offset = args.offset;
            if (!cache.has(offset)) {
                const pending = page(args);
                cache.set(offset, size <= textLimit ? pending : pending.finally(() => cache.delete(offset)));
            }
            return cache.get(offset);
        };
    }

    if (tools.read_file) {
        const readFile = tools.read_file;
        tools.read_file = async (args = {}) => {
            const ranged = args?.start_line !== undefined || args?.limit !== undefined || args?.tail !== undefined;
            const first = await readFile(args);
            if (ranged) return first;
            const {path, stream_version, size_bytes} = first;
            const streaming = first.kind === "file_stream";
            if (first.truncated || (!streaming && first.is_full_file_snapshot === false)) {
                throw failure("read_file", "incomplete snapshot. Use {path, stream:true} for a large file.", first);
            }
            const load = boundedPages(size_bytes, async ({offset}) => {
                const page = offset === 0 ? first : await readFile({
                    path, stream: true, byte_offset: offset, stream_version,
                });
                if (page.truncated || page.kind !== "file_stream" || !stream_version || page.stream_version !== stream_version ||
                    page.path !== path || page.size_bytes !== size_bytes || page.start_byte !== offset ||
                    page.end_byte !== offset + encode(page.raw_text).length || page.end_byte > size_bytes ||
                    page.has_more !== (page.end_byte < size_bytes) || (page.has_more && page.end_byte === offset)) {
                    throw failure("read_file", "file changed or stream has a gap. Reopen the file and restart the scan.", first);
                }
                return page;
            });

            async function* parts() {
                if (!streaming) {
                    if (!first.is_full_file_snapshot || typeof first.raw_text !== "string" ||
                        first.start_byte !== 0 || first.end_byte !== size_bytes) {
                        throw failure("read_file", "incomplete snapshot", first);
                    }
                    yield first.raw_text;
                    return;
                }
                let offset = 0;
                while (true) {
                    const page = await load({offset});
                    yield page.raw_text;
                    if (!page.has_more) return;
                    offset = page.end_byte;
                }
            }

            async function text() {
                if (size_bytes > textLimit) throw failure("read_file", `text exceeds ${textLimit} bytes. Use .lines().`, first);
                const pieces = [];
                for await (const part of parts()) pieces.push(part);
                return pieces.join("");
            }

            async function* lines() {
                // Preserve file escape sequences. UTF-8 pages can split a line or CRLF pair.
                let carry = "";
                for await (const part of parts()) {
                    let start = 0;
                    while (start < part.length) {
                        const lf = part.indexOf("\n", start);
                        const end = lf < 0 ? part.length : lf + 1;
                        if (carry.length + end - start > lineLimit) throw failure("read_file", `line exceeds ${lineLimit} bytes`, first);
                        const line = carry + part.slice(start, end);
                        if (line.length * 3 > lineLimit && encode(line).length > lineLimit) {
                            throw failure("read_file", `line exceeds ${lineLimit} bytes`, first);
                        }
                        if (lf < 0) {
                            carry = line;
                            break;
                        }
                        yield line.slice(0, line.endsWith("\r\n") ? -2 : -1);
                        carry = "";
                        start = end;
                    }
                }
                if (carry) yield carry;
            }
            return withReaders(streaming ? {path, size_bytes} : first, text, lines);
        };
    }

    if (read) {
        tools.read_output = async (args = {}) => {
            const ranged = args?.offset !== undefined || args?.limit !== undefined;
            const first = await read(args);
            if (ranged) return first;
            const {output_id, total_bytes, complete, capture_truncated, cleanup_incomplete} = first;
            const reference = Object.freeze({id: output_id, offset: 0, bytes: total_bytes});
            const source = retainedSource(reference, first);
            function reader(stream = "stdout") {
                if (stream !== "stdout" && stream !== "stderr") throw new TypeError("expected stdout or stderr");
                return outputStream(source, stream);
            }
            const out = {output_id, total_bytes, complete, capture_truncated, cleanup_incomplete};
            function chunks() {
                return pages(reference, async args => {
                    const page = args.offset === 0 ? first : await read(args);
                    verifyPage(page, reference, args.offset);
                    return page;
                });
            }
            function line_records(stream) {
                if (stream !== undefined && stream !== "stdout" && stream !== "stderr") {
                    throw new TypeError("expected stdout or stderr");
                }
                return linesFromChunks(chunks(), stream, 0);
            }
            Object.defineProperties(out, {chunks: {value: chunks}, line_records: {value: line_records}});
            return withReaders(out, async stream => reader(stream).text(), async function* (stream) {
                yield* reader(stream).lines();
            });
        };
    }

    if (tools.run_command) {
        const run = tools.run_command;
        tools.run_command = async (args) => {
            const facts = await run(args);
            if (facts?.termination !== "exited" || !Number.isInteger(facts.exit_code)) {
                const detail = facts?.signal == null
                    ? "exit code unavailable" : `process terminated by signal ${facts.signal}`;
                throw failure("run_command", detail, facts);
            }
            const output_ref = Object.freeze(facts.output_ref);
            const capture_complete = facts.capture_complete;
            const inline = facts.inline_pipes;
            const source = retainedSource(output_ref);
            return Object.freeze({
                exit_code: facts.exit_code,
                duration_ms: facts.duration_ms,
                output_ref,
                capture_complete,
                stdout: outputStream(source, "stdout", facts.stdout_bytes, capture_complete, inline?.stdout),
                stderr: outputStream(source, "stderr", facts.stderr_bytes, capture_complete, inline?.stderr),
            });
        };
    }

    async function* pages({id, offset}, load) {
        while (true) {
            const result = await load({id, offset, limit: defaultLimit});
            if (result.truncated || result.offset !== offset || result.next_offset < offset ||
                (result.has_more && result.next_offset === offset)) {
                throw failure("read_output", "incomplete or inconsistent byte range");
            }
            yield result;
            if (!result.has_more) return;
            offset = result.next_offset;
        }
    }

    async function* linesFromChunks(chunks, stream, offset, checkLength) {
        const pending = new Map();
        let lastChunk;
        for await (const chunk of chunks) {
            lastChunk = chunk;
            for (const segment of chunk.segments) {
                if (stream !== undefined && segment.stream !== stream) continue;
                if (!pending.has(segment.stream)) {
                    pending.set(segment.stream, {
                        buffer: new Uint8Array(lineLimit),
                        startsLine: offset === 0,
                        bytes: 0,
                    });
                }
                const line = pending.get(segment.stream);
                const raw = segmentBytes(segment);
                let start = 0;
                while (start < raw.length) {
                    const lf = raw.indexOf(10, start);
                    const end = lf < 0 ? raw.length : lf + 1;
                    if (!line.bytes) line.offset = segment.offset + start;
                    if (line.bytes < lineLimit) {
                        const keep = Math.min(end - start, lineLimit - line.bytes);
                        line.buffer.set(raw.subarray(start, start + keep), line.bytes);
                    }
                    line.bytes += end - start;
                    if (checkLength) checkLength(line.bytes);
                    line.nextOffset = segment.offset + end;
                    start = end;
                    if (lf >= 0) {
                        yield renderLine(segment.stream, line, chunk, true);
                        line.bytes = 0;
                        line.startsLine = true;
                    }
                }
            }
        }
        for (const [stream, line] of pending) {
            if (line.bytes) yield renderLine(stream, line, lastChunk, false);
        }
    }

    function segmentBytes(segment) {
        if (segment.raw_bytes instanceof Uint8Array) return segment.raw_bytes;
        return segment.raw_bytes ? Uint8Array.from(segment.raw_bytes) : encode(segment.text);
    }

    function decodeCompleteText(bytes, failure, rawHint) {
        const value = decode(bytes, true, true);
        if (value.lossy_utf8) failure(`output could not be decoded losslessly.${rawHint}`);
        return value.text;
    }

    function outputFailure(reference, reason) {
        throw failure("read_output", reason, {output_ref: reference});
    }

    // Diagnostics allow partial captures, but byte positions must still be trustworthy.
    function verifyPage(chunk, reference, requestedOffset) {
        const end = reference.offset + reference.bytes;
        if (chunk.output_id !== reference.id || chunk.offset !== requestedOffset || chunk.total_bytes !== end) {
            outputFailure(reference, "retained output changed or does not start at the requested offset");
        }
        if (chunk.lossy_utf8 && !chunk.segments.some(segment => segment.raw_bytes)) {
            outputFailure(reference, "output could not be decoded losslessly");
        }
        let offset = chunk.offset;
        const bytes = [];
        const lengths = {stdout: 0, stderr: 0};
        for (const segment of chunk.segments) {
            if (segment.offset !== offset || !Number.isSafeInteger(segment.bytes) || segment.bytes < 0 ||
                (segment.stream !== "stdout" && segment.stream !== "stderr")) {
                outputFailure(reference, "gap in retained output");
            }
            const raw = segment.raw_bytes ?? encode(segment.text);
            if (raw.length !== segment.bytes) outputFailure(reference, "gap in retained output");
            bytes.push(raw);
            offset += segment.bytes;
            lengths[segment.stream] += segment.bytes;
        }
        if (offset !== chunk.next_offset || offset > end || chunk.has_more !== (offset < end)) {
            outputFailure(reference, "retained output ended early or has inconsistent offsets");
        }
        return {lengths, bytes};
    }

    function retainedSource(reference, first) {
        async function page(args) {
            const chunk = first && args.offset === 0 ? first : await read(args);
            if (chunk.truncated || !chunk.complete || chunk.capture_truncated || chunk.cleanup_incomplete) {
                outputFailure(reference, "capture is incomplete. Use (await tools.read_output({id})).chunks() for retained bytes.");
            }
            const {lengths, bytes} = verifyPage(chunk, reference, args.offset);
            const stdout = new Uint8Array(lengths.stdout);
            const stderr = new Uint8Array(lengths.stderr);
            let out = 0, err = 0;
            for (let i = 0; i < bytes.length; i++) {
                const raw = bytes[i];
                if (chunk.segments[i].stream === "stdout") {
                    stdout.set(raw, out);
                    out += raw.length;
                } else {
                    stderr.set(raw, err);
                    err += raw.length;
                }
            }
            return {stdout, stderr, offset: chunk.offset, next_offset: chunk.next_offset, has_more: chunk.has_more};
        }
        return {reference, load: boundedPages(reference.bytes, page)};
    }

    function outputStream({reference, load}, stream, size, captureComplete = true, inline) {
        const rawHint = read ? " Use (await tools.read_output({id})).chunks() for raw bytes." : " Give the retained output reference to the host for inspection.";

        function failure(reason) {
            outputFailure(reference, `${stream}: ${reason}`);
        }

        async function* chunks() {
            if (!captureComplete) failure(`capture is incomplete.${rawHint}`);
            if (size === 0) return;
            if (inline) {
                if (inline.length !== size) failure("inline output size differs from the command result");
                yield {complete: true, segments: [{stream, offset: reference.offset, raw_bytes: inline}]};
                return;
            }
            if (!read) failure("tools.read_output is required to read retained command output");
            let observed = 0;
            for await (const page of pages(reference, load)) {
                const raw = page[stream];
                observed += raw.length;
                if (size !== undefined && observed > size) failure("retained output size differs from the command result");
                if (raw.length) yield {complete: true, segments: [{stream, offset: page.offset, raw_bytes: raw}]};
                if (observed === size) return;
            }
            if (size !== undefined && observed !== size) failure("retained output size differs from the command result");
        }

        async function text() {
            if (size > textLimit) failure(`text exceeds ${textLimit} bytes. Use .lines().`);
            const bytes = new Uint8Array(Math.min(size ?? reference.bytes, textLimit));
            let written = 0;
            for await (const chunk of chunks()) {
                for (const segment of chunk.segments) {
                    const raw = segmentBytes(segment);
                    if (written + raw.length > textLimit) failure(`text exceeds ${textLimit} bytes. Use .lines().`);
                    bytes.set(raw, written);
                    written += raw.length;
                }
            }
            return decodeCompleteText(bytes.subarray(0, written), failure, rawHint);
        }

        async function* lines() {
            const checkLength = (bytes) => {
                if (bytes > lineLimit) failure(`line exceeds ${lineLimit} bytes.${rawHint}`);
            };
            for await (const line of linesFromChunks(chunks(), stream, reference.offset, checkLength)) {
                if (line.lossy_utf8) failure(`output could not be decoded losslessly.${rawHint}`);
                yield line.text;
            }
        }

        return withReaders(
            {stream, bytes: size, capture_complete: captureComplete, output_ref: reference},
            text, lines,
        );
    }

    function renderLine(stream, line, chunk, endedWithLf) {
        const bytes = line.buffer.subarray(0, Math.min(line.bytes, lineLimit));
        const truncated = line.bytes > lineLimit;
        const {text, lossy_utf8} = decode(bytes, line.startsLine, !truncated && (endedWithLf || chunk.complete));
        return {
            text: endedWithLf && !truncated ? text.replace(/\r?\n$/, "") : text,
            stream,
            offset: line.offset,
            next_offset: line.nextOffset,
            bytes: line.bytes,
            lossy_utf8,
            truncated,
            complete: chunk.complete,
            capture_truncated: chunk.capture_truncated ?? false,
            cleanup_incomplete: chunk.cleanup_incomplete ?? false,
        };
    }

    return Object.freeze(tools);
})
