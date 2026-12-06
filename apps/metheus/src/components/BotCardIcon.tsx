import {
  ArrowDownToLine, ArrowLeft, ArrowRight, ArrowUpFromLine, Bell, BellOff, Calendar, CalendarDays,
  Camera, Check, ChevronFirst, ChevronLast, CircleAlert, CircleHelp, CircleUserRound, Ellipsis,
  EllipsisVertical, Eye, EyeOff, FastForward, Folder, Heart, HeartOff, House, Image, Info,
  Lock, LockOpen, Mail, MapPin, Menu, Paperclip, Pause, Pencil, Phone, Play, Plus, Printer,
  RefreshCw, Rewind, Search, Send, Settings, Share2, ShoppingCart, Square, Star, StarHalf,
  StarOff, Trash2, TriangleAlert, User, Volume, Volume1, Volume2, VolumeX, Wallet, X,
} from "lucide-react";

// A2UI catalog names mapped to the app's icon library.
const icons = {
  accountCircle: CircleUserRound, add: Plus, arrowBack: ArrowLeft, arrowForward: ArrowRight,
  attachFile: Paperclip, calendarToday: Calendar, call: Phone, camera: Camera, check: Check,
  close: X, delete: Trash2, download: ArrowDownToLine, edit: Pencil, event: CalendarDays,
  error: CircleAlert, fastForward: FastForward, favorite: Heart, favoriteOff: HeartOff,
  folder: Folder, help: CircleHelp, home: House, info: Info, locationOn: MapPin, lock: Lock,
  lockOpen: LockOpen, mail: Mail, menu: Menu, moreVert: EllipsisVertical, moreHoriz: Ellipsis,
  notificationsOff: BellOff, notifications: Bell, pause: Pause, payment: Wallet, person: User,
  phone: Phone, photo: Image, play: Play, print: Printer, refresh: RefreshCw, rewind: Rewind,
  search: Search, send: Send, settings: Settings, share: Share2, shoppingCart: ShoppingCart,
  skipNext: ChevronLast, skipPrevious: ChevronFirst, star: Star, starHalf: StarHalf,
  starOff: StarOff, stop: Square, upload: ArrowUpFromLine, visibility: Eye, visibilityOff: EyeOff,
  volumeDown: Volume1, volumeMute: VolumeX, volumeOff: Volume, volumeUp: Volume2, warning: TriangleAlert,
};

export function BotCardIcon({ name }: { name: unknown }) {
  if (typeof name === "string" && Object.hasOwn(icons, name)) {
    const Icon = icons[name as keyof typeof icons];
    return <Icon aria-hidden="true" className="size-4 shrink-0" />;
  }
  if (name && typeof name === "object" && "svgPath" in name && typeof name.svgPath === "string") {
    return <svg aria-hidden="true" viewBox="0 0 24 24" className="size-4 shrink-0 fill-current">
      <path d={name.svgPath} />
    </svg>;
  }
  return null;
}
