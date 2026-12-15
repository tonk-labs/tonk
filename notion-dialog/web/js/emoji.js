// Emoji picker: a curated set with search names.

import { h, icon } from './util.js';
import { popover } from './menus.js';

const DATA = {
  'People': `😀 grinning smile happy|😃 smiley happy|😄 smile happy joy|😁 grin|😆 laughing|😅 sweat smile|🤣 rofl laugh|😂 joy tears laugh|🙂 slightly smiling|🙃 upside down|😉 wink|😊 blush|😇 innocent halo|🥰 love hearts|😍 heart eyes|🤩 star struck|😘 kiss|😋 yum|😛 tongue|😜 wink tongue|🤪 zany|🤑 money|🤗 hug|🤭 hand over mouth|🤫 shush quiet|🤔 thinking|🤐 zipper|🤨 raised eyebrow|😐 neutral|😑 expressionless|😶 no mouth|😏 smirk|😒 unamused|🙄 eye roll|😬 grimace|😌 relieved|😔 pensive|😪 sleepy|😴 sleeping|😷 mask sick|🤒 thermometer sick|🤕 bandage hurt|🤢 nauseated|🤮 vomit|🥵 hot|🥶 cold|🥴 woozy|😵 dizzy|🤯 exploding head mind blown|🤠 cowboy|🥳 party|😎 cool sunglasses|🤓 nerd|🧐 monocle|😕 confused|😟 worried|🙁 frown|😮 open mouth|😯 hushed|😲 astonished|😳 flushed|🥺 pleading|😦 frowning|😨 fearful|😰 anxious|😥 sad relieved|😢 cry|😭 sob|😱 scream|😖 confounded|😣 persevere|😞 disappointed|😓 sweat|😩 weary|😫 tired|🥱 yawn|😤 triumph|😡 angry pout|😠 angry|🤬 cursing|😈 devil|💀 skull|💩 poop|🤡 clown|👻 ghost|👽 alien|🤖 robot|😺 cat smile|👋 wave hello|🤚 raised back of hand|✋ hand|🖖 vulcan|👌 ok|🤌 pinched|✌️ victory peace|🤞 fingers crossed|🤟 love you|🤘 rock|🤙 call me|👈 point left|👉 point right|👆 point up|👇 point down|☝️ index up|👍 thumbs up like|👎 thumbs down|✊ fist|👊 punch|👏 clap|🙌 raised hands|👐 open hands|🤲 palms up|🤝 handshake|🙏 pray thanks|✍️ writing|💪 muscle strong|🧠 brain|👀 eyes look|👁️ eye|👶 baby|🧒 child|👦 boy|👧 girl|🧑 person|👨 man|👩 woman|🧓 older person|👮 police|🕵️ detective|💂 guard|👷 construction worker|🤴 prince|👸 princess|🧙 mage wizard|🧚 fairy|🧛 vampire|🧜 merperson|🧝 elf|🦸 superhero|🦹 villain|🙋 raising hand|🤷 shrug|🤦 facepalm|🧑‍💻 technologist developer coder|🧑‍🎨 artist|🧑‍🚀 astronaut|🧑‍🔬 scientist|🧑‍🏫 teacher|🧑‍⚕️ health worker|🧑‍🍳 cook|👥 people group|🗣️ speaking head`,
  'Animals & Nature': `🐶 dog|🐱 cat|🐭 mouse|🐹 hamster|🐰 rabbit bunny|🦊 fox|🐻 bear|🐼 panda|🐨 koala|🐯 tiger|🦁 lion|🐮 cow|🐷 pig|🐸 frog|🐵 monkey|🐔 chicken|🐧 penguin|🐦 bird|🐤 chick|🦆 duck|🦅 eagle|🦉 owl|🦇 bat|🐺 wolf|🐗 boar|🐴 horse|🦄 unicorn|🐝 bee|🐛 bug|🦋 butterfly|🐌 snail|🐞 ladybug|🐜 ant|🕷️ spider|🐢 turtle|🐍 snake|🦎 lizard|🦖 t-rex dinosaur|🦕 sauropod dinosaur|🐙 octopus|🦑 squid|🦀 crab|🐠 fish tropical|🐟 fish|🐬 dolphin|🐳 whale|🦈 shark|🐊 crocodile|🐅 tiger|🦓 zebra|🦍 gorilla|🐘 elephant|🦒 giraffe|🐪 camel|🦘 kangaroo|🐄 cow|🐑 sheep|🐐 goat|🦌 deer|🐕 dog|🐈 cat|🐓 rooster|🦃 turkey|🦚 peacock|🦜 parrot|🦢 swan|🐇 rabbit|🦝 raccoon|🦔 hedgehog|🐾 paw prints|🌵 cactus|🎄 christmas tree|🌲 evergreen tree|🌳 tree|🌴 palm tree|🌱 seedling sprout|🌿 herb|☘️ shamrock|🍀 four leaf clover luck|🍁 maple leaf|🍂 fallen leaf autumn|🍃 leaves|🌾 rice|🌷 tulip|🌹 rose|🥀 wilted|🌺 hibiscus|🌸 cherry blossom|🌼 blossom|🌻 sunflower|🌞 sun face|🌝 moon face|🌙 crescent moon|🌎 earth americas|🌍 earth europe africa|🌏 earth asia|🪐 planet saturn|💫 dizzy star|⭐ star|🌟 glowing star|✨ sparkles|⚡ lightning zap|☄️ comet|🔥 fire hot|🌈 rainbow|☀️ sun|⛅ partly cloudy|☁️ cloud|🌧️ rain|⛈️ storm|❄️ snowflake|☃️ snowman|🌊 wave water|💧 droplet|☔ umbrella rain`,
  'Food & Drink': `🍏 green apple|🍎 apple|🍐 pear|🍊 orange|🍋 lemon|🍌 banana|🍉 watermelon|🍇 grapes|🍓 strawberry|🫐 blueberries|🍈 melon|🍒 cherries|🍑 peach|🥭 mango|🍍 pineapple|🥥 coconut|🥝 kiwi|🍅 tomato|🍆 eggplant|🥑 avocado|🥦 broccoli|🥬 leafy green|🥒 cucumber|🌶️ hot pepper|🌽 corn|🥕 carrot|🧄 garlic|🧅 onion|🥔 potato|🥐 croissant|🥯 bagel|🍞 bread|🥖 baguette|🧀 cheese|🥚 egg|🍳 cooking egg|🥞 pancakes|🧇 waffle|🥓 bacon|🥩 steak|🍗 poultry leg|🍖 meat|🌭 hot dog|🍔 burger|🍟 fries|🍕 pizza|🥪 sandwich|🌮 taco|🌯 burrito|🥗 salad|🍝 spaghetti pasta|🍜 ramen noodles|🍲 stew|🍛 curry|🍣 sushi|🍱 bento|🥟 dumpling|🍤 shrimp|🍙 rice ball|🍚 rice|🍰 cake|🎂 birthday cake|🧁 cupcake|🥧 pie|🍫 chocolate|🍬 candy|🍭 lollipop|🍮 custard|🍯 honey|🍩 doughnut|🍪 cookie|🍿 popcorn|🥜 peanuts|☕ coffee|🍵 tea|🧃 juice box|🥤 cup straw|🧋 bubble tea|🍶 sake|🍺 beer|🍻 cheers beers|🥂 champagne toast|🍷 wine|🥃 whiskey|🍸 cocktail|🍹 tropical drink|🧉 mate|🧊 ice|🥄 spoon|🍴 fork knife|🍽️ plate`,
  'Activity': `⚽ soccer|🏀 basketball|🏈 football|⚾ baseball|🎾 tennis|🏐 volleyball|🏉 rugby|🎱 billiards|🏓 ping pong|🏸 badminton|🥅 goal|🏒 hockey|🏏 cricket|⛳ golf|🏹 archery|🎣 fishing|🥊 boxing|🥋 martial arts|🎽 running shirt|🛹 skateboard|⛸️ ice skate|🎿 ski|🏂 snowboarder|🏋️ weight lifting|🤸 cartwheel|⛹️ bouncing ball|🧘 yoga meditate|🏄 surfing|🏊 swimming|🚴 cycling|🧗 climbing|🏆 trophy|🥇 gold medal first|🥈 silver medal|🥉 bronze medal|🏅 medal|🎖️ military medal|🎗️ ribbon|🎫 ticket|🎟️ admission tickets|🎪 circus|🎭 theater|🎨 art palette|🎬 clapper film|🎤 microphone|🎧 headphones|🎼 score music|🎹 piano|🥁 drum|🎷 saxophone|🎺 trumpet|🎸 guitar|🎻 violin|🎲 dice game|♟️ chess|🎯 target dart bullseye|🎳 bowling|🎮 video game|🎰 slot machine|🧩 puzzle|🪁 kite|🎉 party popper tada celebrate|🎊 confetti|🎈 balloon|🎁 gift present|🎀 ribbon bow`,
  'Travel & Places': `🚗 car|🚕 taxi|🚙 suv|🚌 bus|🏎️ race car|🚓 police car|🚑 ambulance|🚒 fire engine|🚚 truck|🚜 tractor|🛵 scooter|🏍️ motorcycle|🚲 bicycle|🛴 kick scooter|🚨 siren|🚆 train|🚇 metro|🚊 tram|🚝 monorail|🚄 bullet train|✈️ airplane|🛫 departure|🛬 arrival|🚀 rocket launch|🛸 ufo|🚁 helicopter|⛵ sailboat|🚤 speedboat|🛳️ ship|⚓ anchor|⛽ fuel|🚧 construction|🚦 traffic light|🗺️ map|🗿 moai|🗽 statue of liberty|🗼 tower|🏰 castle|🏯 japanese castle|🏟️ stadium|🎡 ferris wheel|🎢 roller coaster|⛲ fountain|⛱️ beach umbrella|🏖️ beach|🏝️ island|🏜️ desert|🌋 volcano|⛰️ mountain|🏔️ snow mountain|🗻 fuji|🏕️ camping|⛺ tent|🏠 house home|🏡 house garden|🏘️ houses|🏢 office building|🏬 department store|🏣 post office|🏥 hospital|🏦 bank|🏨 hotel|🏪 store|🏫 school|🏛️ classical building|⛪ church|🕌 mosque|🌁 foggy|🌃 night stars|🏙️ cityscape|🌄 sunrise mountains|🌅 sunrise|🌆 dusk city|🌉 bridge night|🌌 milky way|🎆 fireworks|🎇 sparkler|🗾 japan map|🧭 compass`,
  'Objects': `⌚ watch|📱 phone mobile|💻 laptop computer|⌨️ keyboard|🖥️ desktop computer|🖨️ printer|🖱️ mouse|💽 disk|💾 floppy save|💿 cd|📀 dvd|📷 camera|📸 camera flash|📹 video camera|🎥 movie camera|📞 telephone|☎️ phone|📺 tv|📻 radio|🎙️ studio microphone|⏱️ stopwatch|⏰ alarm clock|🕰️ clock|⌛ hourglass|⏳ hourglass flowing|📡 satellite|🔋 battery|🔌 plug|💡 bulb idea light|🔦 flashlight|🕯️ candle|🧯 extinguisher|💸 money wings|💵 dollar|💴 yen|💶 euro|💷 pound|💰 money bag|💳 credit card|💎 gem diamond|⚖️ scales balance|🧰 toolbox|🔧 wrench|🔨 hammer|⚒️ hammer pick|🛠️ tools|⛏️ pick|🔩 nut bolt|⚙️ gear settings|🧱 brick|⛓️ chains|🧲 magnet|🔫 water pistol|💣 bomb|🧨 firecracker|🔪 knife|🗡️ dagger|⚔️ swords|🛡️ shield|🔮 crystal ball|📿 beads|🧿 nazar|💈 barber|⚗️ alembic|🔭 telescope|🔬 microscope|🕳️ hole|💊 pill|💉 syringe|🩺 stethoscope|🧬 dna|🦠 microbe|🧫 petri dish|🧪 test tube|🌡️ thermometer|🧹 broom|🧺 basket|🧻 paper roll|🚽 toilet|🛁 bathtub|🧼 soap|🔑 key|🗝️ old key|🚪 door|🛋️ couch|🛏️ bed|🧸 teddy bear|🖼️ framed picture|🛍️ shopping bags|🛒 cart|🎁 gift|✉️ envelope|📧 email|📨 incoming envelope|📩 envelope arrow|📤 outbox|📥 inbox|📦 package box|🏷️ label tag|📪 mailbox|📮 postbox|📜 scroll|📃 page curl|📄 page document|📑 bookmark tabs|📊 bar chart|📈 chart up increasing|📉 chart down decreasing|🗒️ spiral notepad|🗓️ spiral calendar|📆 calendar tear-off|📅 calendar date|🗑️ wastebasket trash|📇 card index|🗃️ card file box database|🗳️ ballot box|🗄️ file cabinet|📋 clipboard|📁 folder|📂 open folder|🗂️ dividers|🗞️ newspaper|📰 news|📓 notebook|📔 notebook decorative|📒 ledger|📕 red book|📗 green book|📘 blue book|📙 orange book|📚 books library|📖 open book read|🔖 bookmark|🧷 safety pin|🔗 link|📎 paperclip|🖇️ paperclips|📐 triangle ruler|📏 ruler|🧮 abacus|📌 pushpin|📍 round pin location|✂️ scissors|🖊️ pen|🖋️ fountain pen|✒️ nib|🖌️ paintbrush|🖍️ crayon|📝 memo note write|✏️ pencil|🔍 magnifier search|🔎 magnifier right|🔏 locked pen|🔐 locked key|🔒 locked|🔓 unlocked`,
  'Symbols': `❤️ red heart love|🧡 orange heart|💛 yellow heart|💚 green heart|💙 blue heart|💜 purple heart|🖤 black heart|🤍 white heart|🤎 brown heart|💔 broken heart|❣️ heart exclamation|💕 two hearts|💞 revolving hearts|💓 beating heart|💗 growing heart|💖 sparkling heart|💘 cupid|💝 heart ribbon|💟 heart decoration|☮️ peace|✝️ cross|☪️ star crescent|🕉️ om|☸️ dharma|✡️ star of david|🔯 six pointed star|☯️ yin yang|♈ aries|♉ taurus|♊ gemini|♋ cancer|♌ leo|♍ virgo|♎ libra|♏ scorpio|♐ sagittarius|♑ capricorn|♒ aquarius|♓ pisces|🆔 id|⚛️ atom|✴️ eight pointed star|🆚 vs|💮 white flower|🉐 bargain|㊙️ secret|㊗️ congratulations|🅰️ a button|🅱️ b button|🆎 ab|🆑 cl|🅾️ o button|🆘 sos|❌ cross mark x|⭕ circle|🛑 stop sign|⛔ no entry|📛 name badge|🚫 prohibited|💯 hundred|💢 anger|♨️ hot springs|🚷 no pedestrians|🔞 no under eighteen|📵 no phones|❗ exclamation|❕ white exclamation|❓ question|❔ white question|‼️ double exclamation|⁉️ exclamation question|🔅 dim|🔆 bright|⚠️ warning|🚸 children crossing|🔱 trident|⚜️ fleur-de-lis|🔰 beginner|♻️ recycle|✅ check mark done|🈯 reserved|💹 chart yen|❇️ sparkle|✳️ eight spoked asterisk|❎ cross mark button|🌐 globe meridians web|💠 diamond dot|Ⓜ️ m circled|🌀 cyclone|💤 zzz sleep|🏧 atm|🚾 water closet|♿ wheelchair|🅿️ parking|🈳 vacancy|🚹 mens|🚺 womens|🚼 baby symbol|🚻 restroom|🚮 litter|🎦 cinema|📶 signal|🔣 symbols|ℹ️ information|🔤 abc|🔡 lowercase|🔠 uppercase|🆖 ng|🆗 ok button|🆙 up|🆒 cool|🆕 new|🆓 free|0️⃣ zero|1️⃣ one|2️⃣ two|3️⃣ three|4️⃣ four|5️⃣ five|6️⃣ six|7️⃣ seven|8️⃣ eight|9️⃣ nine|🔟 ten|🔢 numbers|#️⃣ hash|*️⃣ asterisk|▶️ play|⏸️ pause|⏯️ play pause|⏹️ stop|⏺️ record|⏭️ next|⏮️ previous|⏩ fast forward|⏪ rewind|🔀 shuffle|🔁 repeat|🔂 repeat one|◀️ reverse|🔼 up button|🔽 down button|➡️ right arrow|⬅️ left arrow|⬆️ up arrow|⬇️ down arrow|↗️ up right|↘️ down right|↙️ down left|↖️ up left|↕️ up down|↔️ left right|🔄 counterclockwise refresh|➕ plus|➖ minus|➗ divide|✖️ multiply|♾️ infinity|💲 dollar sign|💱 exchange|™️ trademark|©️ copyright|®️ registered|〰️ wavy dash|➰ curly loop|✔️ check|☑️ ballot check|🔘 radio button|🔴 red circle|🟠 orange circle|🟡 yellow circle|🟢 green circle|🔵 blue circle|🟣 purple circle|⚫ black circle|⚪ white circle|🟤 brown circle|🔺 red triangle up|🔻 red triangle down|🔸 orange diamond small|🔹 blue diamond small|🔶 orange diamond|🔷 blue diamond|🟥 red square|🟧 orange square|🟨 yellow square|🟩 green square|🟦 blue square|🟪 purple square|⬛ black square|⬜ white square|🟫 brown square|🔈 speaker|🔇 mute|🔔 bell notification|🔕 no bell|📣 megaphone|📢 loudspeaker announce|💬 speech bubble comment|💭 thought bubble|🗯️ anger bubble|♠️ spades|♣️ clubs|♥️ hearts|♦️ diamonds|🃏 joker|🎴 flower cards|🀄 mahjong|🕐 one oclock`,
  'Flags': `🏁 checkered flag finish|🚩 red flag|🎌 crossed flags|🏴 black flag|🏳️ white flag|🏳️‍🌈 rainbow flag|🏴‍☠️ pirate flag|🇺🇸 united states usa|🇬🇧 united kingdom uk|🇨🇦 canada|🇦🇺 australia|🇳🇿 new zealand|🇮🇪 ireland|🇫🇷 france|🇩🇪 germany|🇮🇹 italy|🇪🇸 spain|🇵🇹 portugal|🇳🇱 netherlands|🇧🇪 belgium|🇨🇭 switzerland|🇦🇹 austria|🇸🇪 sweden|🇳🇴 norway|🇩🇰 denmark|🇫🇮 finland|🇮🇸 iceland|🇵🇱 poland|🇺🇦 ukraine|🇬🇷 greece|🇹🇷 turkey|🇮🇱 israel|🇪🇬 egypt|🇿🇦 south africa|🇳🇬 nigeria|🇰🇪 kenya|🇮🇳 india|🇨🇳 china|🇯🇵 japan|🇰🇷 south korea|🇸🇬 singapore|🇮🇩 indonesia|🇹🇭 thailand|🇻🇳 vietnam|🇵🇭 philippines|🇧🇷 brazil|🇦🇷 argentina|🇲🇽 mexico|🇨🇱 chile|🇨🇴 colombia|🇪🇺 european union`,
};

export const CATEGORIES = Object.entries(DATA).map(([name, list]) => ({
  name,
  items: list.split('|').map((s) => {
    const sp = s.indexOf(' ');
    return { e: s.slice(0, sp), n: s.slice(sp + 1) };
  }),
}));

const ALL = CATEGORIES.flatMap((c) => c.items);

export function randomEmoji() {
  const pool = CATEGORIES.filter((c) => c.name !== 'Flags' && c.name !== 'Symbols').flatMap((c) => c.items);
  return pool[Math.floor(Math.random() * pool.length)].e;
}

function recent() {
  try { return JSON.parse(localStorage.getItem('recent-emoji') || '[]'); } catch { return []; }
}

function remember(e) {
  try {
    const list = [e, ...recent().filter((x) => x !== e)].slice(0, 24);
    localStorage.setItem('recent-emoji', JSON.stringify(list));
  } catch {}
}

// Open the picker; onPick(emoji | null) — null removes.
export function emojiPicker(anchor, onPick, { removable = true } = {}) {
  const input = h('input', { class: 'text-input', placeholder: 'Filter…' });
  const grid = h('div', { class: 'emoji-grid' });
  const pick = (e) => { remember(e); pop.close(); onPick(e); };
  const render = () => {
    grid.textContent = '';
    const q = input.value.trim().toLowerCase();
    const groups = q
      ? [{ name: 'Results', items: ALL.filter((x) => q.split(/\s+/).every((w) => x.n.includes(w))) }]
      : [{ name: 'Recent', items: recent().map((e) => ({ e, n: '' })) }, ...CATEGORIES];
    for (const g of groups) {
      if (!g.items.length) continue;
      grid.append(h('div', { class: 'cat' }, g.name),
        h('div', { class: 'cells' }, g.items.map((x) => h('button', { title: x.n, onclick: () => pick(x.e) }, x.e))));
    }
    if (!grid.childElementCount) grid.append(h('div', { class: 'menu-empty' }, 'No emoji found'));
  };
  input.addEventListener('input', render);
  const content = h('div', { style: { display: 'flex', flexDirection: 'column', height: '100%' } },
    h('div', { class: 'emoji-head' },
      h('span', { class: 'tab on' }, 'Emoji'),
      h('span', { class: 'spacer' }),
      h('button', { class: 'tb-btn', onclick: () => pick(randomEmoji()) }, icon('restore', 14), 'Random'),
      removable ? h('button', { class: 'tb-btn', onclick: () => { pop.close(); onPick(null); } }, 'Remove') : null),
    h('div', { class: 'emoji-search' }, input),
    grid);
  const pop = popover(anchor, content, { class: 'emoji-pop' });
  render();
  setTimeout(() => input.focus(), 0);
  return pop;
}
