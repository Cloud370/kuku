import { LLMock } from "@copilotkit/aimock";

const mock = await LLMock.create({
  host: "127.0.0.1", port: 0, strict: true, policy: { requiredHeaders: "enforce" },
});
console.log(mock.port);
process.stdin.resume().on("end", () => mock.stop());
