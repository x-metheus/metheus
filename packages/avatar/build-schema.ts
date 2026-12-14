import { avatarJsonSchema } from "./src/schema";

await Bun.write("dist/avatar.schema.json", JSON.stringify(avatarJsonSchema(), null, 2) + "\n");
