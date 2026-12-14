import { createCatalog } from "./definition";
import { moods } from "./styles/moods";
import { pixelbot } from "./styles/pixelbot";
import { sprouts } from "./styles/sprouts";

export const catalog = createCatalog(pixelbot, moods, sprouts);
