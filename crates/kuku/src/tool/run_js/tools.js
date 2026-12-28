(function install(tools, methods, encode, decode, lineLimit, textLimit) {
    for (const {name} of methods) {
        const call = tools[name];
        tools[name] = async (args = {}) => call(args);
    }
    tools.methods = Object.freeze(methods);
    const read = tools.read_output;
    const readSchema = methods.find(({name}) => name === "read_output")?.input_schema;
    const defaultLimit = readSchema?.properties?.limit?.default;

    // Keep the low-level reply intact, including its JSON representation.
    function withReaders(reply, text, lines) {
        return Object.defineProperties(reply, {
            text: {value: text},
            json: {value: async (...args) => JSON.parse(await text(...args))},
            lines: {value: lines},
        });
    }

    function checkedResult({status, result, truncated, error}) {
        if (status !== "ok") throw new Error(error ?? status);
        if (truncated) throw new Error("read was truncated");
        return result;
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
        tools.read_file = async (args) => {
            const reply = await readFile(args);
            const first = reply.result;
            const {path, stream_version, size_bytes} = first ?? {};
            const load = boundedPages(size_bytes, async ({offset}) => {
                const page = offset === 0 ? first : checkedResult(await readFile({
                    path, stream: true, byte_offset: offset, stream_version,
                }));
                if (page.kind !== "file_stream" || !stream_version || page.stream_version !== stream_version ||
                    page.path !== path || page.size_bytes !== size_bytes || page.start_byte !== offset ||
                    page.end_byte !== offset + encode(page.raw_text).length || page.end_byte > size_bytes ||
                    page.has_more !== (page.end_byte < size_bytes) || (page.has_more && page.end_byte === offset)) {
                    throw new Error("read_file: file changed or stream has a gap");
                }
                return page;
            });

            async function* parts() {
                const file = checkedResult(reply);
                if (file.kind !== "file_stream") {
                    if (!file.is_full_file_snapshot || typeof file.raw_text !== "string" ||
                        file.start_byte !== 0 || file.end_byte !== size_bytes) {
                        throw new Error("read_file: incomplete snapshot. Read the whole file or inspect result.raw_text for this range.");
                    }
                    yield file.raw_text;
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
                if (size_bytes > textLimit) throw new Error(`read_file: text exceeds ${textLimit} bytes. Use .lines().`);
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
                        if (carry.length + end - start > lineLimit) throw new Error(`read_file: line exceeds ${lineLimit} bytes`);
                        const line = carry + part.slice(start, end);
                        if (line.length * 3 > lineLimit && encode(line).length > lineLimit) {
                            throw new Error(`read_file: line exceeds ${lineLimit} bytes`);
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
            return withReaders(reply, text, lines);
        };
    }

    if (read) {
        tools.read_output = async (args) => {
            const reply = await read(args);
            let source;
            function reader(stream = "stdout") {
                if (stream !== "stdout" && stream !== "stderr") throw new TypeError("expected stdout or stderr");
                if (!source) {
                    const first = checkedResult(reply);
                    const reference = Object.freeze({id: first.output_id, offset: 0, bytes: first.total_bytes});
                    source = retainedSource(reference, first);
                }
                return outputStream(source, stream);
            }
            return withReaders(reply, async stream => reader(stream).text(), async function* (stream) {
                yield* reader(stream).lines();
            });
        };
    }

    if (tools.run_command) {
        const run = tools.run_command;
        tools.run_command = async (args) => {
            const response = await run(args);
            const facts = response.result;
            if (response.status !== "ok" || facts?.termination !== "exited" || !Number.isInteger(facts.exit_code)) {
                const detail = response.error ?? (facts?.signal == null
                    ? "exit code unavailable" : `process terminated by signal ${facts.signal}`);
                const error = new Error(`run_command: ${detail}`);
                error.status = response.status === "ok" ? "error" : response.status;
                error.program = facts?.program;
                error.termination = facts?.termination;
                error.signal = facts?.signal;
                error.output_ref = facts?.output_ref;
                throw error;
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

    async function readPage(args) {
        return checkedResult(await read(args));
    }

    async function* output_chunks({offset = 0, limit = defaultLimit, ...source}, load = readPage) {
        while (true) {
            const result = await load({...source, offset, limit});
            yield result;
            if (!result.has_more) return;
            if (result.next_offset <= offset) throw new Error("read_output did not advance");
            offset = result.next_offset;
            if (source.name !== undefined) source = {id: result.output_id, search: source.search};
        }
    }

    async function* output_lines({stream, offset = 0, search, ...source}) {
        if (stream !== undefined && stream !== "stdout" && stream !== "stderr") {
            throw new TypeError("output_lines stream must be stdout or stderr");
        }
        if (search !== undefined) throw new TypeError("output_lines requires unfiltered output");
        yield* linesFromChunks(output_chunks({...source, offset}), stream, offset);
    }

    async function* linesFromChunks(chunks, stream, offset, checkLength) {
        const pending = new Map();
        let lastChunk;
        for await (const chunk of chunks) {
            lastChunk = chunk;
            if (chunk.filtered) throw new Error("output_lines requires unfiltered output");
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
        const error = new Error(reason);
        error.output_ref = reference;
        throw error;
    }

    // Verify every merged offset before separating the page into compact pipe buffers.
    function retainedSource(reference, first) {
        async function page(args) {
            const chunk = first && args.offset === 0 ? first : await readPage(args);
            const end = reference.offset + reference.bytes;
            if (!chunk.complete || chunk.capture_truncated || chunk.cleanup_incomplete || chunk.filtered) {
                outputFailure(reference, "capture is incomplete. Use tools.output_chunks for retained bytes.");
            }
            if (chunk.output_id !== reference.id || chunk.offset !== args.offset || chunk.total_bytes !== end) {
                outputFailure(reference, "retained output changed or does not start at the requested offset");
            }
            if (chunk.lossy_utf8 && !chunk.segments.some(segment => segment.raw_bytes)) {
                outputFailure(reference, "output could not be decoded losslessly");
            }
            let offset = chunk.offset;
            const lengths = {stdout: 0, stderr: 0};
            for (const segment of chunk.segments) {
                if (segment.offset !== offset || !Number.isSafeInteger(segment.bytes) || segment.bytes < 0 ||
                    (segment.stream !== "stdout" && segment.stream !== "stderr")) {
                    outputFailure(reference, "gap in retained output");
                }
                offset += segment.bytes;
                lengths[segment.stream] += segment.bytes;
            }
            if (offset !== chunk.next_offset || offset > end || chunk.has_more !== (offset < end)) {
                outputFailure(reference, "retained output ended early or has inconsistent offsets");
            }
            const stdout = new Uint8Array(lengths.stdout);
            const stderr = new Uint8Array(lengths.stderr);
            let out = 0, err = 0;
            for (const segment of chunk.segments) {
                const raw = segmentBytes(segment);
                if (raw.length !== segment.bytes) outputFailure(reference, "gap in retained output");
                if (segment.stream === "stdout") {
                    stdout.set(raw, out);
                    out += raw.length;
                } else {
                    stderr.set(raw, err);
                    err += raw.length;
                }
            }
            return {stdout, stderr, offset: chunk.offset, next_offset: offset, has_more: chunk.has_more};
        }
        return {reference, load: boundedPages(reference.bytes, page)};
    }

    function outputStream({reference, load}, stream, size, captureComplete = true, inline) {
        const rawHint = read ? " Use tools.output_chunks for raw bytes." : " Give the retained output reference to the host for inspection.";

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
            for await (const page of output_chunks({id: reference.id, offset: reference.offset}, load)) {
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

        function toJSON() {
            if (captureComplete) {
                if (size === 0) return "";
                if (inline && inline.length === size) {
                    const decoded = decode(Uint8Array.from(inline), true, true);
                    if (!decoded.lossy_utf8) return decoded.text;
                }
            }
            return {stream, bytes: size, capture_complete: captureComplete, output_ref: reference};
        }

        const readers = {text, json: async () => JSON.parse(await text()), lines};
        return Object.freeze(Object.defineProperty(readers, "toJSON", {value: toJSON}));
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
            capture_truncated: chunk.capture_truncated,
        };
    }

    if (read) {
        tools.output_chunks = args => output_chunks(args);
        tools.output_lines = output_lines;
    }
    return Object.freeze(tools);
})
