import { createCatalog } from "./definition";
import { cats } from "./styles/cats";
import { dogs } from "./styles/dogs";
import { gaze } from "./styles/gaze";
import { gaze3d } from "./styles/gaze-3d";
import { initialFace } from "./styles/initial-face";
import { moods } from "./styles/moods";
import { pixelbot } from "./styles/pixelbot";
import { sprouts } from "./styles/sprouts";

export const catalog = createCatalog(pixelbot, moods, gaze, gaze3d, initialFace, sprouts, cats, dogs);
