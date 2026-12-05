// FurrVI trainer menu. Fixed text fields and solid Scaleform drawing primitives.
import flash.display.Shape;
import flash.display.Sprite;
import flash.geom.Matrix;
import flash.text.AntiAliasType;
import flash.text.Font;
import flash.text.GridFitType;
import flash.text.TextField;
import flash.text.TextFormat;
import flash.text.TextFormatAlign;

@:font("DejaVuSans.ttf", "\u0020-\u0021")
class MenuFont extends Font {}

@:font("DejaVuSans-Bold.ttf", "\u0020-\u007E\u2026\u203A")
class MenuFontBold extends Font {}

class MenuView extends Sprite {
	static inline var X = 48.0;
	static inline var Y = 42.0;
	static inline var W = 480.0;
	static inline var SCALE = 1.45;
	static inline var HEADER_H = 102.0;
	static inline var LOGO_SIZE = 58;
	static inline var LOGO_H = 76.0;
	// Top of the logo fields: centres the capitals in the header with even space above and below.
	static inline var LOGO_TOP = 18.0;
	// Italic lean (tan of about 12 degrees), applied as a skew so no oblique font is embedded.
	static inline var LOGO_SKEW = 0.21;
	static inline var META_H = 32.0;
	static inline var ROW_H = 40.0;
	static inline var ROW_GAP = 6.0;
	static inline var ROW_TOP = 12.0;
	static inline var ROW_INSET = 12.0;
	static inline var MAX_ROWS = 10;
	static inline var WHITE = 0xF6F4FA;
	static inline var DARK_TEXT = 0x1D112D;
	static inline var NEON = 0xCE4CFF;

	var panel = new Shape();
	var logo = new Sprite();
	var pageTitle:TextField;
	var searchField:TextField;
	var counter:TextField;
	var labels:Array<TextField> = [];
	var details:Array<TextField> = [];

	public function new() {
		super();
		Font.registerFont(MenuFont);
		Font.registerFont(MenuFontBold);
		var regular = new MenuFont().fontName;
		var bold = new MenuFontBold().fontName;
		addChild(panel);
		addChild(logo);

		var logoY = Y + LOGO_TOP;
		for (offset in [-2, 2]) {
			logoLayer(bold, offset, logoY + 2, 0x08060D, 0x8B18A5);
		}
		logoLayer(bold, 0, logoY + 2, 0x08060D, 0xEB56F5);
		logoLayer(bold, 0, logoY, WHITE, 0xD7A0FF);
		var mid = logoY + LOGO_H * 0.46;
		logo.transform.matrix = new Matrix(1, 0, -LOGO_SKEW, 1, LOGO_SKEW * mid, 0);

		var metaY = Y + HEADER_H + 5;
		pageTitle = makeText(this, bold, 32, WHITE, X + 20, Y + 27, W - 40, 48, TextFormatAlign.CENTER);
		searchField = makeText(this, bold, 15, 0xDBBFF3, X + 20, metaY, W - 120, META_H, TextFormatAlign.LEFT);
		counter = makeText(this, bold, 15, 0xDFD1ED, X + W - 95, metaY, 75, META_H, TextFormatAlign.RIGHT);
		for (i in 0...MAX_ROWS) {
			var y = rowY(i) + 7;
			labels.push(makeText(this, bold, 18, WHITE, X + 27, y, W - 158, ROW_H, TextFormatAlign.LEFT));
			details.push(makeText(this, bold, 18, WHITE, X + W - 131, y, 104, ROW_H, TextFormatAlign.RIGHT));
		}

		scaleX = scaleY = SCALE;
		x = X * (1 - SCALE);
		y = Y * (1 - SCALE);
		visible = false;
	}

	function makeText(parent:Sprite, font:String, size:Int, color:Int, x:Float, y:Float,
			width:Float, height:Float, align:TextFormatAlign, value:String = ""):TextField {
		var field = new TextField();
		field.embedFonts = true;
		field.selectable = false;
		field.antiAliasType = AntiAliasType.ADVANCED;
		field.gridFitType = GridFitType.NONE;
		field.defaultTextFormat = new TextFormat(font, size, color, null, null, null, null, null, align);
		field.x = x;
		field.y = y;
		field.width = width;
		field.height = height;
		if (value.length > 0) field.text = value;
		parent.addChild(field);
		return field;
	}

	/** One layer of the wordmark: "FurrVI" centred across the panel, "VI" in its own colour. */
	function logoLayer(font:String, dx:Float, y:Float, furrColor:Int, viColor:Int) {
		var field = makeText(logo, font, LOGO_SIZE, furrColor, X + dx, y, W, LOGO_H, TextFormatAlign.CENTER, "FurrVI");
		field.setTextFormat(new TextFormat(font, LOGO_SIZE, viColor, null, null, null, null, null, TextFormatAlign.CENTER), 4, 6);
	}

	static inline function rowY(index:Int):Float {
		return Y + HEADER_H + META_H + ROW_TOP + index * (ROW_H + ROW_GAP);
	}

	function rounded(x:Float, y:Float, w:Float, h:Float, radius:Float, color:Int, alpha:Float = 1) {
		panel.graphics.beginFill(color, alpha);
		panel.graphics.drawRoundRect(x, y, w, h, radius, radius);
		panel.graphics.endFill();
	}

	function drawPanel(count:Int, highlighted:Int) {
		var height = rowY(count - 1) - Y + ROW_H + 14;
		panel.graphics.clear();
		rounded(X - 3, Y - 3, W + 6, height + 6, 20, NEON, 0.15);
		rounded(X, Y, W, height, 16, 0x0C0914, 0.96);
		rounded(X + 3, Y + 3, W - 6, HEADER_H + 12, 13, 0x1D112A);
		panel.graphics.beginFill(0x0A0710);
		panel.graphics.drawRect(X + 3, Y + HEADER_H, W - 6, META_H);
		panel.graphics.endFill();
		panel.graphics.lineStyle(1.5, NEON, 0.8);
		panel.graphics.drawRoundRect(X + 1, Y + 1, W - 2, height - 2, 16, 16);
		panel.graphics.lineStyle();

		for (i in 0...count) {
			var y = rowY(i);
			var selected = i == highlighted;
			if (selected) {
				rounded(X + ROW_INSET - 2, y - 2, W - 2 * ROW_INSET + 4, ROW_H + 4, 12, 0xED77F6, 0.42);
			}
			rounded(X + ROW_INSET, y, W - 2 * ROW_INSET, ROW_H, 10, selected ? 0xEDD6FF : 0x231A32);
		}
	}

	@:keep public function viper_set(titleText:String, search:String, counterText:String, rows:String,
			highlighted:Int, descriptionText:String):Bool {
		var isRoot = titleText == "FurrVI" || titleText == "Furr VI";
		var lines = rows == null || rows == "" ? [] : rows.split("\n");
		var count = Std.int(Math.min(lines.length, MAX_ROWS));
		drawPanel(count == 0 ? 1 : count, highlighted);

		logo.visible = isRoot;
		pageTitle.visible = !isRoot;
		pageTitle.text = isRoot || titleText == null ? "" : titleText;
		searchField.text = search == null || search.length == 0 ? "" : "Search: " + search + "_";
		counter.text = counterText == null ? "" : counterText;

		for (i in 0...MAX_ROWS) {
			var label = labels[i];
			var detail = details[i];
			label.visible = i < count || (count == 0 && i == 0);
			detail.visible = i < count;
			if (i >= count) continue;

			var parts = lines[i].split("\t");
			label.text = parts.length > 1 ? parts[1] : "";
			detail.text = switch (parts[0]) {
				case "s": "›";
				case "0": "[ ]";
				case "1": "[x]";
				default: parts.length > 2 ? parts[2] : "";
			};
			label.textColor = i == highlighted ? DARK_TEXT : WHITE;
			detail.textColor = i == highlighted ? DARK_TEXT : 0xDCBAF6;
			if (!isRoot) {
				var labelValue = parts.length > 1 ? parts[1] : "";
				if (HanRows.localized(labelValue) && HanRows.paint(panel.graphics, labelValue,
					X + 29, rowY(i) + 11, W - 162, false, i == highlighted ? DARK_TEXT : WHITE))
					label.text = "";
				var detailValue = parts.length > 2 && parts[0] != "s" && parts[0] != "0" && parts[0] != "1" ? parts[2] : "";
				if (HanRows.localized(detailValue) && HanRows.paint(panel.graphics, detailValue,
					X + W - 129, rowY(i) + 11, 100, true, i == highlighted ? DARK_TEXT : 0xDCBAF6))
					detail.text = "";
			}
		}
		if (count == 0) {
			labels[0].text = "No items";
			labels[0].textColor = WHITE;
		}
		visible = true;
		return true;
	}

	@:keep public function viper_hide():Bool {
		visible = false;
		return true;
	}
}

/**
 * The chat vote panel (Chaos mode): a heading and up to six bars on the right of the screen, each bar
 * filled by its share of the votes. Shown through `viper_vote` in the overlay instance of this movie,
 * independent of the menu.
 */
class VotePanel extends Sprite {
	static inline var W = 440.0;
	// Drawn at the panel's own origin; viper_vote places and scales the panel on the stage.
	static inline var X = 0.0;
	static inline var Y = 0.0;
	// Gaps to the screen's right and bottom edges, in 1080p pixels (above the bottom-right HUD).
	static inline var MARGIN_RIGHT = 48.0;
	static inline var MARGIN_BOTTOM = 170.0;
	static inline var HEAD_H = 52.0;
	static inline var ROW_H = 42.0;
	static inline var GAP = 12.0;
	static inline var MAX = 6;
	static inline var FILL = 0x9B30FF;

	var bars = new Shape();
	var head:TextField;
	var headShadow:TextField;
	var labels:Array<TextField> = [];
	var shadows:Array<TextField> = [];

	public function new(bold:String) {
		super();
		addChild(bars);
		headShadow = text(bold, 30, 0x000000, X + 2, Y + 2, W, HEAD_H, TextFormatAlign.CENTER);
		head = text(bold, 30, 0xFFFFFF, X, Y, W, HEAD_H, TextFormatAlign.CENTER);
		for (i in 0...MAX) {
			var y = rowY(i) + 8;
			shadows.push(text(bold, 20, 0x000000, X + 15, y + 1.5, W - 26, ROW_H, TextFormatAlign.LEFT));
			labels.push(text(bold, 20, 0xFFFFFF, X + 14, y, W - 26, ROW_H, TextFormatAlign.LEFT));
		}
		visible = false;
	}

	static inline function rowY(i:Int):Float {
		return Y + HEAD_H + 6 + i * (ROW_H + GAP);
	}

	function text(font:String, size:Int, color:Int, x:Float, y:Float, w:Float, h:Float, align:TextFormatAlign):TextField {
		var f = new TextField();
		f.embedFonts = true;
		f.selectable = false;
		f.antiAliasType = AntiAliasType.ADVANCED;
		f.gridFitType = GridFitType.NONE;
		f.defaultTextFormat = new TextFormat(font, size, color, null, null, null, null, null, align);
		f.x = x;
		f.y = y;
		f.width = w;
		f.height = h;
		addChild(f);
		return f;
	}

	/**
	 * Bottom-right of the stage, at the size it has on a 1080p screen. The overlay's view is as big as
	 * the game's UI, not this movie's 1920x1080, so fixed stage positions landed top-middle in game
	 * (2026-11-29): the stage's real size is read each time.
	 */
	function place(count:Int) {
		var sw = 1920.0;
		var sh = 1080.0;
		var st = flash.Lib.current.stage;
		if (st != null && st.stageWidth > 0 && st.stageHeight > 0) {
			sw = st.stageWidth;
			sh = st.stageHeight;
		}
		var s = sh / 1080.0;
		var h = HEAD_H + 6 + count * (ROW_H + GAP) - GAP;
		scaleX = scaleY = s;
		x = sw - (W + MARGIN_RIGHT) * s;
		y = sh - (h + MARGIN_BOTTOM) * s;
	}

	@:keep public function viper_vote(spec:String):Bool {
		if (spec == null || spec == "") {
			visible = false;
			return true;
		}
		var lines = spec.split(String.fromCharCode(10));
		head.text = lines[0];
		headShadow.text = lines[0];
		var count = Std.int(Math.min(lines.length - 1, MAX));
		place(count);
		bars.graphics.clear();
		for (i in 0...MAX) {
			var on = i < count;
			labels[i].visible = on;
			shadows[i].visible = on;
			if (!on) continue;
			var parts = lines[i + 1].split(String.fromCharCode(9));
			var fill = parts.length > 1 ? Std.parseFloat(parts[1]) : 0.0;
			if (Math.isNaN(fill) || fill < 0) fill = 0;
			if (fill > 1) fill = 1;
			var y = rowY(i);
			bars.graphics.beginFill(0x2A2A2E, 0.82);
			bars.graphics.drawRect(X, y, W, ROW_H);
			bars.graphics.endFill();
			if (fill > 0) {
				bars.graphics.beginFill(FILL, 0.95);
				bars.graphics.drawRect(X, y, W * fill, ROW_H);
				bars.graphics.endFill();
			}
			labels[i].text = parts[0];
			shadows[i].text = parts[0];
		}
		visible = true;
		return true;
	}
}

/** Static bridge for Scaleform's named Invoke callbacks. */
class MenuBridge {
	static var view:MenuView;
	static var vote:VotePanel;

	public static function attachVote(v:VotePanel):Void {
		vote = v;
	}

	public static function viper_vote(spec:String):Bool {
		return vote != null && vote.viper_vote(spec);
	}

	public static function attach(v:MenuView):Void {
		view = v;
	}

	public static function viper_set(titleText:String, search:String, counterText:String, rows:String,
			highlighted:Int, descriptionText:String):Bool {
		return view != null && view.viper_set(titleText, search, counterText, rows, highlighted, descriptionText);
	}

	public static function viper_hide():Bool {
		return view != null && view.viper_hide();
	}
}

class Menu {
	public static function main() {
		var view = new MenuView();
		MenuBridge.attach(view);
		flash.Lib.current.addChild(view);
		// After MenuView, which registers the fonts.
		var vote = new VotePanel(new MenuFontBold().fontName);
		MenuBridge.attachVote(vote);
		flash.Lib.current.addChild(vote);
	}
}
