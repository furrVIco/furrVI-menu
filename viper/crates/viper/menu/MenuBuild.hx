import haxe.macro.Context;
import haxe.macro.Expr;

/** Gives the movie's root the fields VIper calls. */
class MenuBuild {
	public static macro function rootFields():Array<Field> {
		var fields = Context.getBuildFields();
		var pos = Context.currentPos();
		fields.push({
			name: "viper_set",
			access: [APublic],
			meta: [{name: ":keep", params: [], pos: pos}],
			kind: FFun({
				args: [
					{name: "titleText", type: macro :String},
					{name: "search", type: macro :String},
					{name: "counterText", type: macro :String},
					{name: "rows", type: macro :String},
					{name: "highlighted", type: macro :Int},
					{name: "descriptionText", type: macro :String}
				],
				ret: macro :Bool,
				expr: macro return Menu.MenuBridge.viper_set(titleText, search, counterText, rows, highlighted, descriptionText),
				params: []
			}),
			pos: pos
		});
		fields.push({
			name: "viper_hide",
			access: [APublic],
			meta: [{name: ":keep", params: [], pos: pos}],
			kind: FFun({args: [], ret: macro :Bool, expr: macro return Menu.MenuBridge.viper_hide(), params: []}),
			pos: pos
		});
		fields.push({
			name: "viper_vote",
			access: [APublic],
			meta: [{name: ":keep", params: [], pos: pos}],
			kind: FFun({
				args: [{name: "spec", type: macro :String}],
				ret: macro :Bool,
				expr: macro return Menu.MenuBridge.viper_vote(spec),
				params: []
			}),
			pos: pos
		});
		return fields;
	}
}
