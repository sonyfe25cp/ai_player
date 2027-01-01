import SwiftUI

extension Color {
    init(_ hex: Int) {
        self.init(.sRGB,red:Double(hex >> 16 & 255) / 255,green:Double(hex >> 8 & 255) / 255,blue:Double(hex & 255) / 255,opacity:1)
    }
    static let bg = Color(0x10161b), rail = Color(0x161e24), panel = Color(0x1c262d)
    static let line = Color(0x2d3a42), mild = Color(0x98aab1), ink = Color(0xe9ebe8)
    static let gold = Color(0xebc279), fresh = Color(0x73d3b3), coral = Color(0xff9e86)
}
struct Lamp: View {
    let size: CGFloat
    var ice = false
    var active = false
    var body: some View {
        Canvas { ctx, s in
            ctx.scaleBy(x: s.width/128,y:s.height/128)
            let accent: Color = ice ? Color(0x8edfff) : Color(0xe9bb68)
            let light: Color = ice ? Color(0x59669d) : Color(0x426658)
            let shadow: Color = ice ? Color(0x25324d) : Color(0x1f3839)
            func disc(_ x: CGFloat, _ y: CGFloat, _ r: CGFloat, _ color: Color) {
                ctx.fill(Path(ellipseIn:CGRect(x:x-r,y:y-r,width:r*2,height:r*2)),with:.color(color))
            }
            func shape(_ pts: [CGPoint],_ fill: Color,_ edge: Color) {
                var p = Path()
                p.addLines(pts)
                p.closeSubpath()
                ctx.fill(p,with:.color(fill))
                ctx.stroke(p,with:.color(edge),lineWidth:1.5)
            }
            disc(64,62,48,accent.opacity(active ? 0.16 : 0.06))
            ctx.stroke(Path(ellipseIn:CGRect(x:16,y:14,width:96,height:96)),with:.color(accent.opacity(0.45)), lineWidth:1)
            for a in [0.35,2.45,4.55] { disc(64+cos(a)*48,62+sin(a)*48,2.4,accent) }
            shape([.init(x:36,y:89),.init(x:64,y:76),.init(x:92,y:89),.init(x:100,y:108),.init(x:28,y:108)],shadow,light)
            shape([.init(x:33,y:65),.init(x:35,y:45),.init(x:49,y:32),.init(x:66,y:23),.init(x:88,y:41),.init(x:95,y:65),.init(x:84,y:83),.init(x:43,y:83)],light,accent)
            disc(64,64,22,shadow)
            disc(64,64,20,Color(0x151e25))
            for x: CGFloat in [55,73] {disc(x,60,2.8,accent)}
            disc(66,37,3,accent)
            ctx.fill(Path(roundedRect:CGRect(x:60,y:71,width:8,height:active ? 5 : 1.7),cornerRadius:1.5),with:.color(accent))
            disc(96,94,13,accent.opacity(0.15))
            ctx.fill(Path(roundedRect:CGRect(x:91,y:87,width:10,height:14),cornerRadius:3),with:.color(accent))
            ctx.fill(Path(CGRect(x:95,y:84,width:1.5,height:16)),with:.color(shadow))
        }.frame(width:size,height:size).accessibilityHidden(true)
    }
}

struct Valley: View {
    var body: some View {
        Canvas { c, size in
            let w = size.width, h = size.height
            func pt(_ x: CGFloat, _ y: CGFloat) -> CGPoint { .init(x: x*w, y:y*h) }
            func dot(_ p: CGPoint, _ r: CGFloat, _ shade: Color) {
                c.fill(Path(ellipseIn:CGRect(x:p.x-r,y:p.y-r,width:2*r,height:2*r)),with:.color(shade))
            }
            func ridge(_ points: [CGPoint],_ col: Int) {
                var p = Path()
                p.addLines(points + [pt(1,1),pt(0,1)])
                p.closeSubpath()
                c.fill(p,with:.color(Color(col)))
            }
            c.fill(Path(CGRect(origin:.zero,size:size)),with:.linearGradient(Gradient(colors:[Color(0x192f40),Color(0x395b61)]), startPoint:.zero,endPoint:pt(0,1)))
            for i in 1...33 {
                dot(pt(CGFloat(i*79%101)/105+0.02,CGFloat(i*i*17%47)/115+0.045),i%4==0 ? 1 : 0.6, Color(0xa7c4c4))
            }
            let moon = pt(0.64,0.31)
            for r: CGFloat in [0.27,0.20,0.14,0.105] {dot(moon,r*h,Color.gold.opacity(0.045))}
            dot(moon,h*0.078,Color(0xffdc9d))
            ridge([pt(0,0.44),pt(0.1,0.49),pt(0.21,0.34),pt(0.29,0.46),pt(0.35,0.4),pt(0.52,0.61),pt(0.63,0.5),pt(0.72,0.58),pt(0.88,0.36),pt(1,0.45)],0x3e6369)
            ridge([pt(0,0.46),pt(0.16,0.60),pt(0.31,0.54),pt(0.51,0.70),pt(0.7,0.63),pt(0.79,0.5),pt(0.84,0.54),pt(1,0.4)],0x25414b)
            ridge([pt(0,0.74),pt(1,0.74)],0x2d545d)
            for i in 0...15 {
                let x=0.64 + sin(CGFloat(i)*8.4)*0.05, y=0.75 + CGFloat(i)*0.015
                let point=pt(x,y)
                c.fill(Path(roundedRect:CGRect(x:point.x-w*0.04,y:point.y,width:CGFloat(i%5+1)*0.014*w,height:1.0),cornerRadius:0.5),with:.color(Color.gold.opacity(0.53-Double(i)*0.026)))
            }
            ridge([pt(0,0.70),pt(0.23,0.86),pt(0.49,0.91),pt(0.72,0.98),pt(1,0.82)],0x142d34)
            for i in 0..<22 {
                let x=CGFloat(i < 15 ? i : i+23)/43
                let y=0.72+min(x,1-x)*0.54+(x>0.6 ? 0.13 : 0)
                let tall=(0.11+CGFloat((i*33)%7)*0.028)*(0.94+0.22*cos(Double(i)))
                for level in 0...2 {
                    let base=CGFloat(level)*tall/4
                    let top=pt(x,y-tall+base)
                    let r=(0.02+CGFloat(level)*0.008)*w
                    let b=top.y+tall*h*0.52
                    var p=Path()
                    p.addLines([top,CGPoint(x:top.x-r,y:b),CGPoint(x:top.x+r,y:b)])
                    p.closeSubpath()
                    c.fill(p,with:.color(Color(0x11292f)))
                }
            }
        }.accessibilityHidden(true)
    }
}

struct KeyButton: ButtonStyle {
    var primary=false
    var compact=false
    @Environment(\.isEnabled) var enabled
    func makeBody(configuration: Configuration) -> some View {
        configuration.label.font(.system(size:compact ? 12 : 13,weight:.medium))
            .padding(.horizontal,compact ? 9 : 13).frame(height:compact ? 28 : 34)
            .foregroundStyle(primary ? Color(0x261f17) : Color.ink)
            .background(primary ? Color.gold : Color(0x243039),in: RoundedRectangle(cornerRadius:8))
            .overlay(RoundedRectangle(cornerRadius:8).stroke(primary ? Color.clear : Color(0x35444d)))
            .opacity(!enabled ? 0.48 : (configuration.isPressed ? 0.66 : 1))
    }
}
struct Head: View {
    let name:String, icon:String
    init(_ name:String,_ icon:String) { self.name=name; self.icon=icon }
    var body:some View {
        HStack(spacing:8) { Image(systemName:icon).foregroundStyle(Color.gold); Text(name).font(.system(size:16,weight:.semibold)) }
    }
}
struct Status: View {
    var text:String
    var good:Bool
    var body:some View {
        HStack(spacing:6) { Circle().fill(good ? Color.fresh : Color.mild).frame(width:7,height:7); Text(text).lineLimit(1) }
            .font(.system(size:12)).foregroundStyle(good ? Color.fresh : Color.mild)
    }
}
extension View {
    func panel(_ pad: CGFloat = 16) -> some View {
        self.padding(pad).background(Color.panel,in:RoundedRectangle(cornerRadius:12))
            .overlay(RoundedRectangle(cornerRadius:12).stroke(Color.line))
    }
    func note() -> some View { self.font(.system(size:12.5)).foregroundStyle(Color.mild).lineSpacing(3).fixedSize(horizontal:false,vertical:true) }
}
