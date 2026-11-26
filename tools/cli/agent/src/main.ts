import "./bootstrap.js";
import { main } from "@mariozechner/pi-coding-agent";
import { geeseExtension } from "./geese-extension.js";

await main(process.argv.slice(2), {
  extensionFactories: [geeseExtension],
});
