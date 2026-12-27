//! Native software renderer for the accepted Floating GoXLR design.
//! All geometry is in logical pixels until rasterization; the output is
//! premultiplied BGRA for UpdateLayeredWindow. No browser or device writes.
use crate::brightness::DisplayInfo;
use crate::model::{OpacityTarget, PanelModel, Picker, View};
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use tiny_skia::{Color, FillRule, IntSize, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, PixmapPaint, Stroke, Transform};
use svgtypes::{SimplePathSegment, SimplifyingPathParser};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Rect { pub x: i32, pub y: i32, pub w: i32, pub h: i32 }
impl Rect {
    pub fn contains(&self,x:i32,y:i32)->bool { x>=self.x && y>=self.y && x<self.x+self.w && y<self.y+self.h }
    pub fn has(&self,x:i32,y:i32)->bool { self.contains(x,y) }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum Action {
    Tile(usize), Settings, Tab, Back, Opacity, OpacityTargetBody, OpacityTargetArrow, AutoFold, StartAtLogin, Controls, Sound, OnTop, Edit, Edges, Monitors, Edge(String),
    StepAudio, StepBrightness, EditTile(usize), Add, Remove, Stack, Reset, Source, Icon, Link, SourceGroup(String),
    Option(String), Monitor(u32), CloseMonitors, ScrollArea, Recover,
}
#[derive(Clone, Debug, Serialize)]
pub struct Hit { pub rect: Rect, pub action: Action }
pub struct Frame {
    pub width:u32, pub height:u32, pub pixels:Vec<u8>, pub hits:Vec<Hit>, pub panel_rect:Rect, pub tab_rect:Rect,
    pub editor_board:Option<Rect>, pub editor_x_scale:f32, pub scroll_max:f32, pub tooltip:Option<String>,
}
impl Frame {
    pub fn hit(&self,x:i32,y:i32)->Option<Action> {
        self.hits.iter().rev().find(|h|h.rect.contains(x,y)).map(|h|h.action.clone())
    }
}
#[derive(Clone)]
pub struct Runtime {
    pub audio:Vec<Value>, pub brightness:Vec<Value>, pub displays:Vec<DisplayInfo>, pub display_slots:BTreeMap<String,u32>,
    pub brightness_links:Vec<Vec<u32>>, pub audio_wheel_step:u8, pub brightness_wheel_step:u8,
    pub volume_feedback_enabled:bool, pub cue_available:bool, pub start_at_login:bool, pub present_slots:BTreeSet<u32>, pub active_slot:Option<u32>, pub status:Option<String>, pub dark:bool,
}
impl Default for Runtime {
    fn default()->Self { Self { audio:vec![],brightness:vec![],displays:vec![],display_slots:BTreeMap::new(),brightness_links:vec![],
        audio_wheel_step:25,brightness_wheel_step:25,volume_feedback_enabled:false,cue_available:false,start_at_login:false,present_slots:BTreeSet::new(),active_slot:None,status:None,dark:true } }
}

#[derive(Clone,Copy,Debug,Default)]
struct R { x:f32,y:f32,w:f32,h:f32 }
impl R {
    fn new(x:f32,y:f32,w:f32,h:f32)->Self{Self{x,y,w,h}}
    fn right(self)->f32{self.x+self.w} fn bottom(self)->f32{self.y+self.h}
    fn cx(self)->f32{self.x+self.w/2.} fn cy(self)->f32{self.y+self.h/2.}
    fn center(x:f32,y:f32,w:f32,h:f32)->Self{Self::new(x-w/2.,y-h/2.,w,h)}
    fn inset(self,v:f32)->Self{Self::new(self.x+v,self.y+v,(self.w-2.*v).max(0.),(self.h-2.*v).max(0.))}
    fn intersect(self,o:Self)->Option<Self>{let x=self.x.max(o.x);let y=self.y.max(o.y);let w=self.right().min(o.right())-x;let h=self.bottom().min(o.bottom())-y;(w>0.&&h>0.).then(||Self::new(x,y,w,h))}
    fn px(self,s:f32)->Rect{let x=(self.x*s).round() as i32;let y=(self.y*s).round() as i32;Rect{x,y,w:((self.right()*s).round() as i32-x).max(0),h:((self.bottom()*s).round() as i32-y).max(0)}}
}
#[derive(Clone,Copy)]
struct Theme { ink:u32,shell:u32,face:u32,track:u32,detail:u32,shadow:u32,shadow_alpha:u8,cyan:u32,violet:u32,mint:u32,blue:u32,rose:u32,muted:u32 }
impl Theme {
    fn new(dark:bool)->Self{if dark{Self{ink:0xecedfa,shell:0x191c2c,face:0x24283c,track:0x35394e,detail:0xa9b0d0,shadow:0x050611,shadow_alpha:0xa8,cyan:0x66def1,violet:0xbfabff,mint:0x74e4b8,blue:0x91aefc,rose:0xf3a8cb,muted:0xff8795}}else{Self{ink:0x1f2941,shell:0xf7f7fd,face:0xebedf7,track:0xd7dbea,detail:0x606a84,shadow:0x232f63,shadow_alpha:0x40,cyan:0x007e97,violet:0x704bc2,mint:0x167a65,blue:0x376acc,rose:0xac4f80,muted:0xaf213b}}}
    fn color(self,s:&str)->u32{match s.trim_start_matches("var(--").trim_end_matches(')'){"cyan"=>self.cyan,"violet"=>self.violet,"mint"=>self.mint,"blue"=>self.blue,"rose"=>self.rose,_=>self.detail}}
}
fn mix(a:u32,b:u32,t:f32)->u32 { let f=|s:u32|((((a>>s)&255)as f32*(1.-t)+((b>>s)&255)as f32*t).round() as u32).min(255);(f(16)<<16)|(f(8)<<8)|f(0) }
fn rgba(c:u32,a:u8)->Color { Color::from_rgba8((c>>16)as u8,(c>>8)as u8,c as u8,a) }
fn paint(c:u32,a:u8)->Paint<'static>{let mut p=Paint::default();p.set_color(rgba(c,a));p.anti_alias=true;p}
fn rounded(r:R, radii:[f32;4])->Option<Path>{
    if r.w<=0.||r.h<=0.{return None;} let [tl,tr,br,bl]=radii.map(|v|v.clamp(0.,r.w.min(r.h)/2.));let k=0.5522848;let(x,y,w,h)=(r.x,r.y,r.right(),r.bottom());let mut p=PathBuilder::new();
    p.move_to(x+tl,y);p.line_to(w-tr,y);if tr>0.{p.cubic_to(w-tr+tr*k,y,w,y+tr-tr*k,w,y+tr)}p.line_to(w,h-br);if br>0.{p.cubic_to(w,h-br+br*k,w-br+br*k,h,w-br,h)}p.line_to(x+bl,h);if bl>0.{p.cubic_to(x+bl-bl*k,h,x,h-bl+bl*k,x,h-bl)}p.line_to(x,y+tl);if tl>0.{p.cubic_to(x,y+tl-tl*k,x+tl-tl*k,y,x+tl,y)}p.close();p.finish()
}
fn svg_paths()->&'static BTreeMap<String,Vec<Path>>{
    static ICONS:OnceLock<BTreeMap<String,Vec<Path>>>=OnceLock::new();
    ICONS.get_or_init(||{
        let raw:BTreeMap<String,Vec<String>>=serde_json::from_str(include_str!("../assets/lucide-paths.json")).expect("bundled Lucide paths");
        raw.into_iter().map(|(name,ds)|{let paths=ds.iter().filter_map(|d|{
            let mut b=PathBuilder::new(); for segment in SimplifyingPathParser::from(d.as_str()) { match segment.ok()? {
                SimplePathSegment::MoveTo{x,y}=>b.move_to(x as f32,y as f32),SimplePathSegment::LineTo{x,y}=>b.line_to(x as f32,y as f32),
                SimplePathSegment::CurveTo{x1,y1,x2,y2,x,y}=>b.cubic_to(x1 as f32,y1 as f32,x2 as f32,y2 as f32,x as f32,y as f32),
                SimplePathSegment::Quadratic{x1,y1,x,y}=>b.quad_to(x1 as f32,y1 as f32,x as f32,y as f32),SimplePathSegment::ClosePath=>b.close(),
            }} b.finish()
        }).collect();(name,paths)}).collect()
    })
}
struct Canvas { pix:Pixmap, s:f32 }
impl Canvas {
    fn new(w:u32,h:u32,s:f32)->Result<Self,String>{Ok(Self{pix:Pixmap::new(w,h).ok_or("Render allocation failed")?,s})}
    fn ts(&self)->Transform {Transform::from_scale(self.s,self.s)}
    fn fill_path(&mut self,p:&Path,c:u32,a:u8){let ts=self.ts();self.pix.fill_path(p,&paint(c,a),FillRule::Winding,ts,None);}
    fn stroke_path(&mut self,p:&Path,c:u32,a:u8,width:f32,cap:LineCap){let ts=self.ts();let stroke=Stroke{width,line_cap:cap,line_join:LineJoin::Round,..Stroke::default()};self.pix.stroke_path(p,&paint(c,a),&stroke,ts,None);}
    fn round(&mut self,r:R,radius:f32,c:u32,a:u8){if let Some(p)=rounded(r,[radius;4]){self.fill_path(&p,c,a);}}
    fn corners(&mut self,r:R,radii:[f32;4],c:u32,a:u8){if let Some(p)=rounded(r,radii){self.fill_path(&p,c,a);}}
    fn outline(&mut self,r:R,radius:f32,c:u32,width:f32){if let Some(p)=rounded(r.inset(width/2.),[(radius-width/2.).max(0.);4]){self.stroke_path(&p,c,255,width,LineCap::Round);}}
    fn circle(&mut self,x:f32,y:f32,r:f32,c:u32,a:u8){if let Some(p)=PathBuilder::from_circle(x,y,r){self.fill_path(&p,c,a);}}
    fn circle_line(&mut self,x:f32,y:f32,r:f32,c:u32,width:f32){if let Some(p)=PathBuilder::from_circle(x,y,r){self.stroke_path(&p,c,255,width,LineCap::Butt);}}
    fn line(&mut self,x1:f32,y1:f32,x2:f32,y2:f32,c:u32,w:f32,cap:LineCap){let mut b=PathBuilder::new();b.move_to(x1,y1);b.line_to(x2,y2);if let Some(p)=b.finish(){self.stroke_path(&p,c,255,w,cap);}}
    fn arc(&mut self,x:f32,y:f32,r:f32,start:f32,sweep:f32,c:u32,w:f32){
        if sweep<=0. {return;} if sweep>=359.999{self.circle_line(x,y,r,c,w);return;}
        // Cubic arc segments match the circular CSS conic ring, with butt ends.
        let n=(sweep.abs()/45.).ceil() as usize;let step=sweep.to_radians()/n.max(1) as f32;
        let mut a=(start-90.).to_radians();let mut b=PathBuilder::new();b.move_to(x+r*a.cos(),y+r*a.sin());
        for _ in 0..n {let z=a+step;let k=(step/4.).tan()*4./3.;let p0=(x+r*a.cos(),y+r*a.sin());let p3=(x+r*z.cos(),y+r*z.sin());b.cubic_to(p0.0-k*r*a.sin(),p0.1+k*r*a.cos(),p3.0+k*r*z.sin(),p3.1-k*r*z.cos(),p3.0,p3.1);a=z;}
        if let Some(p)=b.finish(){self.stroke_path(&p,c,255,w,LineCap::Butt);}
    }
    fn icon(&mut self,name:&str,cx:f32,cy:f32,size:f32,c:u32,stroke:f32){
        let paths=svg_paths().get(name).or_else(||svg_paths().get("speaker"));if let Some(paths)=paths{
            let k=size/24.;let tr=Transform::from_row(k*self.s,0.,0.,k*self.s,(cx-size/2.)*self.s,(cy-size/2.)*self.s);
            let stroke=Stroke{width:stroke,line_cap:LineCap::Round,line_join:LineJoin::Round,..Stroke::default()};let p=paint(c,255);
            for path in paths{self.pix.stroke_path(path,&p,&stroke,tr,None);}
        }
    }
    fn text(&mut self,text:&str,r:R,size:f32,bold:bool,c:u32,center:bool){
        let p=r.px(self.s);if text.is_empty()||p.w<=0||p.h<=0{return;}
        if let Some(mask)=gdi_text(text,p.w,p.h,(size*self.s).round().max(1.) as i32,bold,c,center){
            self.pix.draw_pixmap(p.x,p.y,mask.as_ref(),&PixmapPaint::default(),Transform::identity(),None);
        }
    }
}

// System Segoe UI, grayscale AA. A temporary memory DIB is rendered only for
// text in the approved editor/picker/step views; no font or browser dependency.
#[cfg(windows)]
fn gdi_text(text:&str,w:i32,h:i32,size:i32,bold:bool,c:u32,center:bool)->Option<Pixmap>{
    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF,RECT};
    use windows::Win32::Graphics::Gdi::*;
    if w<=0||h<=0||w>4096||h>4096{return None;}
    let mut result=None;
    unsafe{
        let dc=CreateCompatibleDC(None);if dc.0.is_null(){return None;}
        let mut bmi=BITMAPINFO::default();bmi.bmiHeader=BITMAPINFOHEADER{biSize:std::mem::size_of::<BITMAPINFOHEADER>() as u32,biWidth:w,biHeight:-h,biPlanes:1,biBitCount:32,biCompression:BI_RGB.0,..Default::default()};
        let mut bits=std::ptr::null_mut();
        if let Ok(bmp)=CreateDIBSection(Some(dc),&bmi,DIB_RGB_COLORS,&mut bits,None,0){
            let old=SelectObject(dc,HGDIOBJ(bmp.0));
            let font=CreateFontW(-size,0,0,0,if bold{650}else{400},0,0,0,DEFAULT_CHARSET,OUT_DEFAULT_PRECIS,CLIP_DEFAULT_PRECIS,ANTIALIASED_QUALITY,0,w!("Segoe UI Variable"));
            if !bits.is_null()&&!font.0.is_null(){
                let oldfont=SelectObject(dc,HGDIOBJ(font.0));let bytes=std::slice::from_raw_parts_mut(bits as *mut u8,(w*h*4)as usize);bytes.fill(0);
                SetBkMode(dc,TRANSPARENT);SetTextColor(dc,COLORREF(0xffffff));
                let mut rect=RECT{left:0,top:0,right:w,bottom:h};let mut wide:Vec<u16>=text.encode_utf16().take(512).collect();
                DrawTextW(dc,&mut wide,&mut rect,DT_SINGLELINE|DT_VCENTER|DT_NOPREFIX|DT_END_ELLIPSIS|if center{DT_CENTER}else{DT_LEFT});
                let _=GdiFlush();let mut rgba=Vec::with_capacity(bytes.len());let(r,g,b)=((c>>16)as u8,(c>>8)as u8,c as u8);
                for p in bytes.chunks_exact(4){let a=p[0].max(p[1]).max(p[2]);let f=|v:u8|((v as u16*a as u16+127)/255)as u8;rgba.extend_from_slice(&[f(r),f(g),f(b),a]);}
                result=IntSize::from_wh(w as u32,h as u32).and_then(|sz|Pixmap::from_vec(rgba,sz));SelectObject(dc,oldfont);
            }
            if !font.0.is_null(){let _=DeleteObject(HGDIOBJ(font.0));}SelectObject(dc,old);let _=DeleteObject(HGDIOBJ(bmp.0));
        }
        let _=DeleteDC(dc);
    } result
}
#[cfg(not(windows))]
fn gdi_text(_: &str,_:i32,_:i32,_:i32,_:bool,_:u32,_:bool)->Option<Pixmap>{None}

// Runtime lookups never synthesize actual levels; absent/unconfirmed controls
// keep their saved tile and appear disabled. Alias identity remains exact.
fn strval<'a>(v:&'a Value,k:&str)->Option<&'a str>{v.get(k)?.as_str()}
fn audio<'a>(rt:&'a Runtime,id:&str)->Option<&'a Value>{rt.audio.iter().find(|v|strval(v,"id")==Some(id))}
fn control_id<'a>(rt:&'a Runtime,id:&'a str)->&'a str{audio(rt,id).and_then(|x|strval(x,"controlId")).unwrap_or(id)}
fn brightness_slot(id:&str)->Option<u32>{id.strip_prefix("display:")?.parse::<u32>().ok().filter(|n|*n>0)}
fn display_for<'a>(rt:&'a Runtime,slot:u32)->Option<&'a DisplayInfo>{rt.displays.iter().find(|d|rt.display_slots.get(&d.id).copied()==Some(slot))}
fn brightness_value<'a>(rt:&'a Runtime,slot:u32)->Option<&'a Value>{let d=display_for(rt,slot)?;rt.brightness.iter().find(|v|strval(v,"id")==Some(d.id.as_str()))}
fn placement(rt:&Runtime,d:&DisplayInfo)->&'static str{
    if d.primary{return "Primary";}
    if let Some(p)=rt.displays.iter().find(|d|d.primary){if d.x+d.width<=p.x{"Left"}else if d.x>=p.x+p.width{"Right"}else if d.y+d.height<=p.y{"Top"}else if d.y>=p.y+p.height{"Bottom"}else{"Display"}}else{"Display"}
}
fn source_label(rt:&Runtime,id:&str)->String{
    if let Some(s)=brightness_slot(id){return display_for(rt,s).map(|d|format!("Monitor {s} {}",placement(rt,d))).unwrap_or_else(||format!("Monitor {s} (unavailable)"));}
    audio(rt,id).and_then(|a|strval(a,"label")).unwrap_or(if id.len()<=24{id}else{"Unavailable audio source"}).to_owned()
}
fn source_icon(rt:&Runtime,id:&str)->String {if brightness_slot(id).is_some(){"sun".into()}else{audio(rt,id).and_then(|x|strval(x,"icon")).unwrap_or("speaker").into()}}
fn read_level(v:Option<&Value>)->Option<f32>{v?.get("level")?.as_f64().filter(|n|n.is_finite()).map(|n|n.clamp(0.,100.)as f32)}
#[derive(Clone,Copy)]
struct DialState{level:f32,available:bool,muted:bool,color:u32}
fn dial_state(rt:&Runtime,source:Option<&str>,t:Theme)->DialState{
    let Some(id)=source else{return DialState{level:0.,available:true,muted:false,color:t.detail};};
    if let Some(slot)=brightness_slot(id){let val=brightness_value(rt,slot);let level=read_level(val);return DialState{level:level.unwrap_or(0.),available:level.is_some()&&val.and_then(|x|x.get("enabled")).and_then(Value::as_bool)==Some(true),muted:false,color:match slot{2=>t.cyan,1=>t.mint,_=>t.blue}};}
    let meta=audio(rt,id);let canonical=audio(rt,control_id(rt,id));let val=canonical.filter(|v|read_level(Some(v)).is_some()).or(meta);let level=read_level(val);
    let fallback=match id{"Game"=>t.cyan,"Music"=>t.violet,"Mic"=>t.mint,"System"=>t.blue,"Chat"=>t.rose,_=>t.detail};
    DialState{level:level.unwrap_or(0.),available:level.is_some()&&meta.and_then(|v|v.get("enabled")).and_then(Value::as_bool)==Some(true),muted:val.and_then(|v|v.get("muted")).and_then(Value::as_bool)==Some(true),color:meta.and_then(|v|strval(v,"color")).map(|x|t.color(x)).unwrap_or(fallback)}
}
const PICKER_ICONS:&[&str]=&["gamepad-2","music-2","mic","monitor","message-circle","headphones","speaker","audio-lines","radio","disc-3","settings","sliders-horizontal","sun"];
#[derive(Clone)]
struct Item {key:String,icon:String,label:String,selected:bool}
fn links(rt:&Runtime,slot:u32)->Vec<u32>{rt.brightness_links.iter().find(|g|g.contains(&slot)).cloned().unwrap_or_else(||vec![slot])}
fn picker_items(panel:&PanelModel,rt:&Runtime)->Vec<Item>{
    let selected=panel.tiles.get(panel.selected);let source=selected.and_then(|t|t.source.as_deref()).unwrap_or("");
    if panel.picker==Picker::Icon{return PICKER_ICONS.iter().map(|i|Item{key:(*i).into(),icon:(*i).into(),label:i.replace('-'," "),selected:selected.is_some_and(|t|t.icon==*i)}).collect();}
    if panel.picker==Picker::Link{
        let Some(slot)=brightness_slot(source)else{return vec![]};let peers=links(rt,slot);let mut slots:Vec<_>=rt.displays.iter().filter_map(|d|rt.display_slots.get(&d.id).copied()).collect();for id in &peers{if !slots.contains(id){slots.push(*id);}}
        return slots.into_iter().filter(|id|*id!=slot).map(|id|{let key=format!("display:{id}");Item{label:source_label(rt,&key),key,icon:"sun".into(),selected:peers.contains(&id)}}).collect();
    }
    let adding=panel.picker==Picker::Add;
    let used=|id:&str|panel.tiles.iter().filter_map(|t|t.source.as_deref()).any(|s|control_id(rt,s)==control_id(rt,id));
    if panel.source_group=="brightness" {
        return rt.displays.iter().filter_map(|d|rt.display_slots.get(&d.id).copied()).map(|s|format!("display:{s}")).filter(|id|!adding||!used(id)).map(|id|Item{selected:!adding&&source==id,label:source_label(rt,&id),icon:"sun".into(),key:id}).collect();
    }
    let windows:BTreeSet<_>=rt.audio.iter().filter(|v|v.get("enabled").and_then(Value::as_bool)==Some(true)&&matches!(strval(v,"group"),Some("playback"|"recording"))).filter_map(|v|strval(v,"id")).map(|id|control_id(rt,id)).collect();
    rt.audio.iter().filter_map(|v|{
        let id=strval(v,"id")?;let group=strval(v,"group").unwrap_or("goxlr");
        if group!=panel.source_group||v.get("enabled").and_then(Value::as_bool)!=Some(true)|| (group=="goxlr"&&windows.contains(control_id(rt,id)))||adding&&used(id){return None;}
        Some(Item{key:id.to_owned(),icon:source_icon(rt,id),label:source_label(rt,id),selected:!adding&&control_id(rt,source)==control_id(rt,id)})
    }).collect()
}

// All sizes follow the accepted preview: 14 px padding, 48 px cells on an 8 px
// snap grid, compact 84/76 px settings circles, 44 px icon actions and tab gap 5.
const PAD:f32=14.; const CELL:f32=48.; const GAP:f32=5.; const SHADOW_PAD:f32=8.;
fn size_for(panel:&PanelModel,rt:&Runtime)->(f32,f32){
    let width=panel.width.clamp(206,300) as f32;
    match panel.view {
        View::Mixer=>{let (minx,miny,maxx,maxy)=panel.layout_bounds();((maxx-minx).max(0.)+CELL+2.*PAD,(maxy-miny).max(0.)+CELL+2.*PAD)},
        View::Settings=>(width,210.),
        View::Controls|View::Edges=>(width,166.),
        View::Editor=>{let w=width+26.;let toolbar=if w-2.*PAD<222.{90.}else{44.};(w,2.*PAD+toolbar+5.+CELL+panel.canvas_rows as f32*8.+5.+44.)},
        View::Picker=>{let items=picker_items(panel,rt);let icon=panel.picker==Picker::Icon;let link=panel.picker==Picker::Link;let cols=if icon{((width-2.*PAD+5.)/49.).floor().max(1.)as usize}else{1};let rows=items.len().div_ceil(cols).max(1);let tabs=if icon||link{0.}else{98.};(width,2.*PAD+44.+5.+tabs+rows as f32*49.-5.)},
        View::Monitors=>(440.,24.+44.+(rt.displays.len().max(1).div_ceil(3) as f32)*115.-7.),
    }
}
fn screen_dip(panel:&PanelModel,rt:&Runtime,s:f32)->(f32,f32){display_for(rt,panel.slot).map(|d|((d.width as f32/s).max(200.),(d.height as f32/s).max(160.))).unwrap_or((2560./s,1440./s))}
fn push(hits:&mut Vec<Hit>,r:R,action:Action,s:f32){let rect=r.px(s);if rect.w>0&&rect.h>0{hits.push(Hit{rect,action});}}
fn hovered(hover:Option<&Action>,a:&Action)->bool{hover==Some(a)}
fn action_btn(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,a:Action,icon:&str,t:Theme,hover:Option<&Action>,enabled:bool,selected:bool){
    if enabled&&hovered(hover,&a){c.round(r,13.,mix(t.face,t.detail,0.13),255);}
    if selected{c.round(r,13.,t.face,255);}
    c.icon(icon,r.cx(),r.cy(),18.,if !enabled{mix(t.shell,t.ink,0.35)}else if selected{t.cyan}else if a==Action::Back{t.detail}else{t.ink},2.);
    if enabled{push(hits,r,a,c.s);}
}
fn check(c:&mut Canvas,r:R,checked:bool,t:Theme,small:bool){let sz=if small{12.}else{19.};let b=R::center(r.cx(),r.cy(),sz,sz);let bg=if checked{mix(t.face,t.cyan,0.13)}else{t.shell};c.round(b,5_f32.min(sz/4.),bg,255);c.outline(b,5_f32.min(sz/4.),if checked{t.cyan}else{t.detail},1.5);if checked{c.icon("check",b.cx(),b.cy(),if small{9.}else{14.},t.cyan,2.);}}
fn dial(c:&mut Canvas,r:R,icon:&str,state:DialState,setup:bool,on:bool,t:Theme){
    let mut face=if state.muted{mix(t.face,t.muted,0.15)}else{t.face};let mut ink=if state.muted{t.muted}else if setup{t.detail}else{t.ink};let mut track=t.track;let mut ring=if state.muted{t.muted}else{state.color};
    if on&&state.available{face=mix(face,ink,0.10);}if !state.available{face=mix(t.shell,face,0.45);ink=mix(t.shell,ink,0.45);ring=mix(t.shell,ring,0.45);track=mix(t.shell,track,0.45);}
    let radius=r.w.min(r.h)/2.;c.circle(r.cx(),r.cy(),radius,face,255);if !setup{c.circle_line(r.cx(),r.cy(),radius-5.,track,2.);c.arc(r.cx(),r.cy(),radius-5.,0.,state.level*3.6,ring,2.);}
    c.icon(icon,r.cx(),r.cy(),22.,ink,1.65);
    if state.muted{let d=27./2_f32.sqrt()/2.;c.line(r.cx()-d,r.cy()+d,r.cx()+d,r.cy()-d,face,5.,LineCap::Round);c.line(r.cx()-d,r.cy()+d,r.cx()+d,r.cy()-d,ink,2.,LineCap::Round);}
}
fn option(c:&mut Canvas,r:R,item:&Item,t:Theme,on:bool,compact:bool){
    let bg=if on{mix(t.face,t.ink,0.10)}else{t.face};c.round(r,10.,bg,255);if item.selected{c.outline(r,10.,t.cyan,1.5);}
    let ink=if item.selected{t.cyan}else{t.ink};
    if compact{c.icon(&item.icon,r.cx(),r.cy(),18.,ink,2.);}else{c.icon(&item.icon,r.x+17.,r.cy(),18.,ink,2.);c.text(&item.label,R::new(r.x+32.,r.y,r.w-39.,r.h),12.,false,ink,false);}
}
fn step_dial(c:&mut Canvas,r:R,icon:&str,value:u8,t:Theme,on:bool){
    let rad=r.w/2.;c.circle(r.cx(),r.cy(),rad,t.face,255);c.arc(r.cx(),r.cy(),rad-5.25,225.,270.,t.track,2.5);c.arc(r.cx(),r.cy(),rad-5.25,225.,(value.clamp(1,100)as f32-1.)/99.*270.,t.cyan,2.5);c.icon(icon,r.cx(),r.cy()-13.,18.,t.detail,2.);
    c.text(&format!("{}%",value.clamp(1,100)),R::center(r.cx(),r.cy()+10.,58.,24.),14.,true,t.ink,true);if on{c.outline(r,rad,t.cyan,1.5);}
}

fn shadow(c:&mut Canvas,r:R,radius:f32,t:Theme){
    // Two soft CPU-rendered shadows, following the accepted 12/38 and 3/9 px
    // CSS shadow shapes. Window padding deliberately remains compact.
    for (dy,spread,alpha) in [(12.,12.,0.10),(12.,8.,0.09),(9.,5.,0.09),(6.,3.,0.10),(3.,2.,0.13),(3.,0.,0.14)]{
        c.round(R::new(r.x-spread,r.y+dy-spread,r.w+2.*spread,r.h+2.*spread),radius+spread,t.shadow,(t.shadow_alpha as f32*alpha).round()as u8);
    }
}
fn tab_draw(c:&mut Canvas,r:R,edge:&str,open:bool,t:Theme,on:bool){
    let (b,corners,angle)=match edge{"left"=>(R::new(r.x,r.y,r.w-17.,r.h),[0.,14.,14.,0.],180.),"top"=>(R::new(r.x,r.y,r.w,r.h-17.),[0.,0.,14.,14.],-90.),"bottom"=>(R::new(r.x,r.y+17.,r.w,r.h-17.),[14.,14.,0.,0.],90.),_=>(R::new(r.x+17.,r.y,r.w-17.,r.h),[14.,0.,0.,14.],0.)};
    c.corners(b,corners,if on{mix(t.shell,t.face,0.16)}else{t.shell},255);
    let theta:f32=angle+if open{0.}else{180.};let a=theta.to_radians();let u=(a.cos(),a.sin());let v=(-u.1,u.0);
    let tip=(b.cx()+3.*u.0,b.cy()+3.*u.1);let p=(b.cx()-2.5*u.0+4.*v.0,b.cy()-2.5*u.1+4.*v.1);let q=(b.cx()-2.5*u.0-4.*v.0,b.cy()-2.5*u.1-4.*v.1);
    c.line(p.0,p.1,tip.0,tip.1,t.ink,2.,LineCap::Butt);c.line(tip.0,tip.1,q.0,q.1,t.ink,2.,LineCap::Butt);
}
fn settings(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,p:&PanelModel,rt:&Runtime,t:Theme,hover:Option<&Action>){
    let inner=r.w-2.*PAD;let mincol=inner.max(188.);let ox=r.x+PAD+(mincol-84.)/2.;let opacity=R::new(ox,r.y+15.,84.,84.);
    c.circle(opacity.cx(),opacity.cy(),42.,t.face,255);c.arc(opacity.cx(),opacity.cy(),36.75,225.,270.,t.track,2.5);c.arc(opacity.cx(),opacity.cy(),36.75,225.,match p.opacity_target{OpacityTarget::Body=>p.opacity,OpacityTarget::Arrow=>p.arrow_opacity}.min(100)as f32/100.*270.,t.cyan,2.5);c.icon("blend",opacity.cx(),opacity.cy(),18.,t.detail,2.);push(hits,opacity,Action::Opacity,c.s);
    action_btn(c,hits,R::new(r.x+PAD,r.y+14.,44.,44.),Action::Back,"arrow-left",t,hover,true,false);
    let right=r.right()-PAD-44.+4.;
    action_btn(c,hits,R::new(right,r.y+14.,44.,44.),Action::Controls,"sliders-horizontal",t,hover,true,false);
    let sound=R::new(right,r.y+58.,44.,44.);if hovered(hover,&Action::Sound){c.round(sound,13.,mix(t.face,t.detail,0.13),255);}c.icon("volume-2",sound.cx(),sound.cy(),18.,t.ink,2.);check(c,R::center(sound.cx()+9.,sound.cy()+9.,12.,12.),rt.volume_feedback_enabled,t,true);push(hits,sound,Action::Sound,c.s);
    let bx=r.x+PAD+(inner-188.).max(0.)/2.;let opts_y=r.y+104.;
    let auto=R::new(bx,opts_y,44.,44.);if hovered(hover,&Action::AutoFold){c.round(auto,13.,mix(t.face,t.detail,0.13),255);}c.icon("panel-right-close",auto.cx(),auto.cy(),18.,t.ink,2.);check(c,R::center(auto.cx()+9.,auto.cy()+9.,12.,12.),p.auto_fold,t,true);push(hits,auto,Action::AutoFold,c.s);
    action_btn(c,hits,R::new(bx+48.,opts_y,44.,44.),Action::OpacityTargetBody,"app-window",t,hover,true,p.opacity_target==OpacityTarget::Body);
    let arrow_icon=match p.edge.as_str(){"left"=>"chevron-left","top"=>"chevron-up","bottom"=>"chevron-down",_=>"chevron-right"};
    action_btn(c,hits,R::new(bx+96.,opts_y,44.,44.),Action::OpacityTargetArrow,arrow_icon,t,hover,true,p.opacity_target==OpacityTarget::Arrow);
    let startup=R::new(bx+144.,opts_y,44.,44.);if hovered(hover,&Action::StartAtLogin){c.round(startup,13.,mix(t.face,t.detail,0.13),255);}c.icon("power",startup.cx(),startup.cy(),18.,t.ink,2.);check(c,R::center(startup.cx()+9.,startup.cy()+9.,12.,12.),rt.start_at_login,t,true);push(hits,startup,Action::StartAtLogin,c.s);
    let y=r.y+152.;
    action_btn(c,hits,R::new(bx,y,44.,44.),Action::Edit,"pencil",t,hover,true,false);
    let top=R::new(bx+48.,y,44.,44.);if hovered(hover,&Action::OnTop){c.round(top,13.,mix(t.face,t.detail,0.13),255);}check(c,top,p.on_top,t,false);push(hits,top,Action::OnTop,c.s);
    action_btn(c,hits,R::new(bx+96.,y,44.,44.),Action::Edges,"monitor",t,hover,true,false);
    action_btn(c,hits,R::new(bx+144.,y,44.,44.),Action::Monitors,"copy-plus",t,hover,true,false);
}
fn controls(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,rt:&Runtime,t:Theme,hover:Option<&Action>){
    action_btn(c,hits,R::new(r.x+14.,r.y+14.,44.,44.),Action::Back,"arrow-left",t,hover,true,false);
    let inner=r.w-28.;let side=(inner-8.)/2.;let size=76_f32.min(side);let y=r.y+14.+44.+(94.-size)/2.;
    for (i,(a,icon,value)) in [(Action::StepAudio,"volume-2",rt.audio_wheel_step),(Action::StepBrightness,"sun",rt.brightness_wheel_step)].into_iter().enumerate(){let x=r.x+14.+i as f32*(side+8.)+(side-size)/2.;let b=R::new(x,y,size,size);step_dial(c,b,icon,value,t,hovered(hover,&a));push(hits,b,a,c.s);}
}
fn edges_view(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,p:&PanelModel,t:Theme,hover:Option<&Action>){
    action_btn(c,hits,R::new(r.x+14.,r.y+14.,44.,44.),Action::Back,"arrow-left",t,hover,true,false);
    let x=r.cx()-66.;let y=r.cy()-66.;c.icon("monitor",r.cx(),r.cy(),31.,t.detail,1.35);
    for (edge,icon,ix,iy) in [("top","chevron-up",1,0),("left","chevron-left",0,1),("right","chevron-right",2,1),("bottom","chevron-down",1,2)]{
        action_btn(c,hits,R::new(x+ix as f32*44.,y+iy as f32*44.,44.,44.),Action::Edge(edge.into()),icon,t,hover,true,p.edge==edge);
    }
}
fn draw_mixer(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,p:&PanelModel,rt:&Runtime,t:Theme,hover:Option<&Action>)->f32{
    let (minx,miny,maxx,maxy)=p.layout_bounds();let fullh=(maxy-miny).max(0.)+CELL;let viewport=r.inset(PAD);let maxscroll=(fullh-viewport.h).max(0.);let scroll=p.scroll.clamp(0.,maxscroll);let scalex=if maxx>minx{((viewport.w-CELL)/(maxx-minx)).min(1.).max(0.05)}else{1.};
    for (i,tile) in p.tiles.iter().enumerate(){let b=R::new(viewport.x+(tile.x-minx)*scalex,viewport.y+tile.y-miny-scroll,CELL,CELL);if b.intersect(viewport).map_or(true,|q|q.w+0.1<CELL||q.h+0.1<CELL){continue;}
        let setting=tile.source.is_none();let a=if setting{Action::Settings}else{Action::Tile(i)};let state=dial_state(rt,tile.source.as_deref(),t);dial(c,b,&tile.icon,state,setting,hovered(hover,&a),t);
        // Unavailable hardware never receives a click/scroll action, but the
        // exact tile stays visible for later recovery/editing.
        if state.available||setting{push(hits,b,a,c.s);}
    } maxscroll
}
fn editor(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,p:&PanelModel,rt:&Runtime,t:Theme,hover:Option<&Action>)->(Option<Rect>,f32,f32){
    let inner=r.inset(PAD);let wrap=inner.w<222.;let toolbar=if wrap{90.}else{44.};
    action_btn(c,hits,R::new(inner.x,inner.y,44.,44.),Action::Back,"arrow-left",t,hover,true,false);
    let x=if wrap{inner.x}else{inner.right()-176.};let y=inner.y+if wrap{46.}else{0.};let chosen=p.tiles.get(p.selected);let can_edit=chosen.is_some_and(|v|v.source.is_some());
    for (i,(a,icon,enabled)) in [(Action::Stack,"rows-3",p.tiles.len()>1),(Action::Reset,"rotate-ccw",true),(Action::Add,"plus",p.tiles.len()<64),(Action::Remove,"minus",can_edit)].into_iter().enumerate(){action_btn(c,hits,R::new(x+i as f32*44.,y,44.,44.),a,icon,t,hover,enabled,false);}
    let fullh=CELL+p.canvas_rows as f32*8.;let b=R::new(inner.x,inner.y+toolbar+5.,inner.w,(inner.h-toolbar-5.-49.).max(0.).min(fullh));let maxscroll=(fullh-b.h).max(0.);let scroll=p.scroll.clamp(0.,maxscroll);let sx=((b.w-CELL)/144.).max(0.01);
    if b.h>0.{
        c.round(b,13.,t.shell,255);let dot=mix(t.shell,t.detail,0.34);let step=((b.w-CELL)/18.).max(1.);let first=(scroll/8.).floor()as i32;
        for j in first.max(0)..=((scroll+b.h)/8.).ceil() as i32+1{let yy=b.y+CELL/2.+j as f32*8.-scroll;if yy<b.y+1.5||yy>b.bottom()-1.5{continue;}for col in 0..=18{let xx=b.x+CELL/2.+col as f32*step;if xx>b.x+1.&&xx<b.right()-1.{c.circle(xx,yy,0.75,dot,255);}}}
        c.outline(b,13.,t.track,1.);
        for (i,tile) in p.tiles.iter().enumerate(){let q=R::new(b.x+tile.x*sx,b.y+tile.y-scroll,CELL,CELL);if q.intersect(b).map_or(true,|z|z.w+0.1<CELL||z.h+0.1<CELL){continue;}
            let a=Action::EditTile(i);let sel=i==p.selected;c.round(q,10.,if hovered(hover,&a){mix(t.face,t.ink,0.10)}else{t.face},255);if sel{c.outline(q,10.,t.cyan,1.5);}let ink=if sel{t.cyan}else{t.ink};c.icon(&tile.icon,q.cx(),q.y+15.,18.,ink,2.);
            c.text(&tile.source.as_deref().map(|id|source_label(rt,id)).unwrap_or_else(||"Settings".into()),R::new(q.x+2.,q.y+27.,q.w-4.,20.),10.,false,ink,true);push(hits,q,a,c.s);
        }
    }
    let link=chosen.and_then(|v|v.source.as_deref()).and_then(brightness_slot).is_some();let count=if link{3}else{2};let x=inner.cx()-count as f32*44./2.;let y=b.bottom()+5.;
    action_btn(c,hits,R::new(x,y,44.,44.),Action::Source,"audio-lines",t,hover,can_edit,false);action_btn(c,hits,R::new(x+44.,y,44.,44.),Action::Icon,"shapes",t,hover,true,false);
    if link{action_btn(c,hits,R::new(x+88.,y,44.,44.),Action::Link,"link",t,hover,true,false);}
    (Some(b.px(c.s)),sx*c.s,maxscroll)
}
fn picker(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,p:&PanelModel,rt:&Runtime,t:Theme,hover:Option<&Action>)->f32{
    let inner=r.inset(PAD);action_btn(c,hits,R::new(inner.x,inner.y,44.,44.),Action::Back,"arrow-left",t,hover,true,false);
    let title=match p.picker{Picker::Add=>"Add tile",Picker::Source=>"Source",Picker::Icon=>"Tile icon",Picker::Link=>"Link monitors"};c.text(title,R::new(inner.x+46.,inner.y,inner.w-46.,44.),12.,true,t.ink,false);
    let icon=p.picker==Picker::Icon;let link=p.picker==Picker::Link;let mut top=inner.y+49.;
    if !icon&&!link {let tw=(inner.w-4.)/2.;for (i,(g,name)) in [("playback","Playback"),("recording","Recording"),("goxlr","GoXLR"),("brightness","Brightness")].into_iter().enumerate(){let a=Action::SourceGroup(g.into());let q=R::new(inner.x+(i%2)as f32*(tw+4.),top+(i/2)as f32*48.,tw,44.);let sel=p.source_group==g;c.round(q,9.,if hovered(hover,&a){mix(t.face,t.ink,0.1)}else{t.face},255);if sel{c.outline(q,9.,t.cyan,1.5);}c.text(name,q,11.,false,if sel{t.cyan}else{t.ink},true);push(hits,q,a,c.s);}top+=98.;}
    let items=picker_items(p,rt);let cols=if icon{((inner.w+5.)/49.).floor().max(1.)as usize}else{1};let cw=(inner.w-(cols-1)as f32*5.)/cols as f32;let area=R::new(inner.x,top,inner.w,(inner.bottom()-top).max(0.));let fullh=items.len().div_ceil(cols).max(1) as f32*49.-5.;let maxscroll=(fullh-area.h).max(0.);let scroll=p.scroll.clamp(0.,maxscroll);
    if items.is_empty(){c.text("No unused sources in this group.",R::new(area.x,area.y,area.w,32.),12.,false,t.detail,true);}
    for(i,item)in items.iter().enumerate(){let q=R::new(area.x+(i%cols)as f32*(cw+5.),area.y+(i/cols)as f32*49.-scroll,cw,44.);if q.intersect(area).map_or(true,|z|z.h+0.1<q.h){continue;}let a=Action::Option(item.key.clone());option(c,q,item,t,hovered(hover,&a),icon);push(hits,q,a,c.s);}
    maxscroll
}
fn monitor_picker(c:&mut Canvas,hits:&mut Vec<Hit>,r:R,p:&PanelModel,rt:&Runtime,t:Theme,hover:Option<&Action>)->f32{
    let inner=r.inset(12.);let head=R::new(inner.x+6.,inner.y,inner.w-50.,44.);c.text("Mixers by monitor",head,16.,true,t.ink,false);action_btn(c,hits,R::new(inner.right()-44.,inner.y,44.,44.),Action::CloseMonitors,"x",t,hover,true,false);
    let mut displays:Vec<_>=rt.displays.iter().collect();displays.sort_by_key(|d|(d.x,d.y));let cols=3usize;let w=(inner.w-14.)/3.;let area=R::new(inner.x,inner.y+44.,inner.w,inner.h-44.);let fullh=displays.len().max(1).div_ceil(cols)as f32*115.-7.;let maxscroll=(fullh-area.h).max(0.);let scroll=p.scroll.clamp(0.,maxscroll);
    for (i,d) in displays.into_iter().enumerate(){let Some(slot)=rt.display_slots.get(&d.id).copied()else{continue};let a=Action::Monitor(slot);let q=R::new(area.x+(i%cols)as f32*(w+7.),area.y+(i/cols)as f32*115.-scroll,w,108.);if q.intersect(area).map_or(true,|s|s.h+0.1<108.){continue;}let occupied=rt.present_slots.contains(&slot);c.round(q,13.,if hovered(hover,&a){mix(t.face,if occupied{t.muted}else{t.cyan},0.12)}else{t.face},255);
        let number=R::center(q.cx(),q.y+22.5,43.,27.);c.outline(number,5.,t.ink,1.5);c.text(&slot.to_string(),number,14.,true,t.ink,true);c.text(placement(rt,d),R::new(q.x,q.y+38.,q.w,17.),12.,true,t.ink,true);c.text(&format!("{} × {}",d.width,d.height),R::new(q.x,q.y+55.,q.w,15.),10.,false,t.detail,true);
        let ink=if occupied{t.muted}else{t.cyan};c.circle(q.cx(),q.y+85.,12.5,mix(t.face,ink,0.13),255);c.icon(if occupied{"minus"}else{"plus"},q.cx(),q.y+85.,15.,ink,2.);push(hits,q,a,c.s);
    }maxscroll
}
fn tooltip(p:&PanelModel,rt:&Runtime,a:&Action)->Option<String>{
    let label=match a{
        Action::Tile(i)=>{let tile=p.tiles.get(*i)?;let source=tile.source.as_deref()?;let name=source_label(rt,source);let st=dial_state(rt,Some(source),Theme::new(rt.dark));
            if !st.available{if let Some(slot)=brightness_slot(source).filter(|slot|display_for(rt,*slot).is_none()){format!("Monitor {slot} · Unavailable")}else{format!("{name} · Unavailable")}}else if brightness_slot(source).is_some(){let slot=brightness_slot(source)?;let g=links(rt,slot);format!("{name} brightness · {}%{}",st.level.round()as u32,if g.len()>1{" · Linked"}else{""})}else if st.muted{format!("{name} · Muted")}else{name}},
        Action::Settings=>"Settings".into(),Action::Tab=>if p.open{"Click to hide · Drag to move".into()}else{"Click to show · Drag to move".into()},Action::Back=>"Back".into(),Action::Opacity=>match p.opacity_target{OpacityTarget::Body=>"Panel opacity · Scroll or arrow keys",OpacityTarget::Arrow=>"Edge arrow opacity · Scroll or arrow keys"}.into(),Action::OpacityTargetBody=>"Panel opacity".into(),Action::OpacityTargetArrow=>"Edge arrow opacity".into(),Action::AutoFold=>"Auto fold when pointer leaves".into(),Action::StartAtLogin=>"Start at login".into(),Action::Controls=>"Scroll steps".into(),Action::Sound=>if !rt.volume_feedback_enabled{"Audio changing sound: off (optional local WAV)".into()}else if !rt.cue_available{"Audio changing sound: no compatible local WAV".into()}else{"Audio changing sound: enabled".into()},Action::OnTop=>"Always on top".into(),Action::Edit=>"Edit layout".into(),Action::Edges=>"Screen edge".into(),Action::Monitors|Action::Recover=>"Manage mixers by monitor".into(),Action::Edge(e)=>format!("{e} edge"),Action::StepAudio=>"Audio right-button scroll step".into(),Action::StepBrightness=>"Brightness right-button scroll step".into(),Action::EditTile(i)=>p.tiles.get(*i).and_then(|x|x.source.as_deref()).map(|id|source_label(rt,id)).unwrap_or_else(||"Settings".into()),Action::Add=>"Add tile".into(),Action::Remove=>"Remove selected tile".into(),Action::Stack=>"Stack vertically".into(),Action::Reset=>"Reset positions".into(),Action::Source=>"Audio or brightness source".into(),Action::Icon=>"Tile icon".into(),Action::Link=>"Link monitors".into(),Action::SourceGroup(g)=>g.clone(),Action::Option(id)=>picker_items(p,rt).into_iter().find(|v|v.key==*id).map(|v|v.label).unwrap_or_default(),Action::Monitor(s)=>format!("{} mixer on Monitor {s}",if rt.present_slots.contains(s){"Remove"}else{"Add or restore"}),Action::CloseMonitors=>"Close".into(),Action::ScrollArea=>return None};Some(label)
}

pub fn render(panel:&PanelModel,runtime:&Runtime,hover:Option<&Action>,dpi:u32)->Result<Frame,String>{
    let s=dpi.clamp(48,384) as f32/96.;let t=Theme::new(runtime.dark);let side=matches!(panel.edge.as_str(),"left"|"right");let (tw,th)=if side{(44.,58.)}else{(58.,44.)};
    let recovery=!panel.present&&panel.view!=View::Monitors;let opened=(panel.present&&panel.open)||panel.view==View::Monitors;
    let (sw,sh)=screen_dip(panel,runtime,s);let (nw,nh)=size_for(panel,runtime);
    let maxpw=(sw-if side{tw+GAP+SHADOW_PAD}else{2.*SHADOW_PAD}).max(100.);let maxph=(sh-if side{2.*SHADOW_PAD}else{th+GAP+SHADOW_PAD}).max(100.);
    let pw=nw.min(maxpw);let ph=nh.min(maxph);
    let (w,h,pr,tr)=if recovery{(176.,44.,R::new(0.,0.,176.,44.),R::default())}else if !opened{(tw,th,R::default(),R::new(0.,0.,tw,th))}else if !panel.present { (pw+2.*SHADOW_PAD,ph+2.*SHADOW_PAD,R::new(SHADOW_PAD,SHADOW_PAD,pw,ph),R::default()) }else if side{
        let w=pw+tw+GAP+SHADOW_PAD;let h=ph.max(th)+2.*SHADOW_PAD;let right=panel.edge=="right";let pr=R::new(if right{SHADOW_PAD}else{tw+GAP},(h-ph)/2.,pw,ph);let tr=R::new(if right{w-tw}else{0.},(h-th)/2.,tw,th);(w,h,pr,tr)
    }else{let w=pw.max(tw)+2.*SHADOW_PAD;let h=ph+th+GAP+SHADOW_PAD;let bottom=panel.edge=="bottom";let pr=R::new((w-pw)/2.,if bottom{SHADOW_PAD}else{th+GAP},pw,ph);let tr=R::new((w-tw)/2.,if bottom{h-th}else{0.},tw,th);(w,h,pr,tr)};
    let width=(w*s).ceil().max(1.)as u32;let height=(h*s).ceil().max(1.)as u32;if width>8192||height>8192||u64::from(width)*u64::from(height)>16_000_000{return Err("Render geometry too large".into());}
    let mut out=Canvas::new(width,height,s)?;let mut hits=vec![];let mut editor_board=None;let mut editor_x_scale=s;let mut scroll_max=0.;
    let panel_hover=hover.is_some_and(|a|*a!=Action::Tab)||runtime.active_slot==Some(panel.slot);
    if opened||recovery{
        let mut layer=Canvas::new(width,height,s)?;let radius=if recovery{12.}else if panel.view==View::Monitors{20.}else{panel.radius.clamp(10,32)as f32};shadow(&mut layer,pr,radius,t);layer.round(pr,radius,t.shell,255);
        if recovery{layer.icon("plus",pr.x+24.,pr.cy(),17.,t.cyan,2.);layer.text("Manage mixers",R::new(pr.x+37.,pr.y,pr.w-44.,pr.h),13.,true,t.ink,false);push(&mut hits,pr,Action::Recover,s);}
        else {push(&mut hits,pr,Action::ScrollArea,s);match panel.view{View::Mixer=>scroll_max=draw_mixer(&mut layer,&mut hits,pr,panel,runtime,t,hover),View::Settings=>settings(&mut layer,&mut hits,pr,panel,runtime,t,hover),View::Controls=>controls(&mut layer,&mut hits,pr,runtime,t,hover),View::Edges=>edges_view(&mut layer,&mut hits,pr,panel,t,hover),View::Editor=>{let(b,x,m)=editor(&mut layer,&mut hits,pr,panel,runtime,t,hover);editor_board=b;editor_x_scale=x;scroll_max=m;},View::Picker=>scroll_max=picker(&mut layer,&mut hits,pr,panel,runtime,t,hover),View::Monitors=>scroll_max=monitor_picker(&mut layer,&mut hits,pr,panel,runtime,t,hover)}}
        let opacity=if panel_hover||recovery||panel.view==View::Monitors{1.}else{panel.opacity.min(100)as f32/100.};out.pix.draw_pixmap(0,0,layer.pix.as_ref(),&PixmapPaint{opacity,..PixmapPaint::default()},Transform::identity(),None);
    }
    if panel.present {let mut tab=Canvas::new(width,height,s)?;let on=hovered(hover,&Action::Tab);tab_draw(&mut tab,tr,&panel.edge,opened,t,on);out.pix.draw_pixmap(0,0,tab.pix.as_ref(),&PixmapPaint{opacity:if on{1.}else{panel.arrow_opacity.min(100)as f32/100.},..PixmapPaint::default()},Transform::identity(),None);push(&mut hits,tr,Action::Tab,s);}
    let mut pixels=out.pix.take();for px in pixels.chunks_exact_mut(4){px.swap(0,2);} // RGBA premultiplied -> BGRA premultiplied.
    Ok(Frame{width,height,pixels,hits,panel_rect:pr.px(s),tab_rect:tr.px(s),editor_board,editor_x_scale,scroll_max,tooltip:hover.and_then(|a|tooltip(panel,runtime,a)).or_else(||runtime.status.clone())})
}

// Separate compact native hover-label image. The host owns its nonactivating
// layered window; no common-control handles or text pointers outlive a call.
#[cfg(windows)]
fn tooltip_text_size(text:&str,font_px:i32)->Option<(i32,i32)>{
    use windows::core::w;
    use windows::Win32::Foundation::SIZE;
    use windows::Win32::Graphics::Gdi::*;
    unsafe {
        let dc=CreateCompatibleDC(None);if dc.0.is_null(){return None;}
        let font=CreateFontW(-font_px,0,0,0,400,0,0,0,DEFAULT_CHARSET,OUT_DEFAULT_PRECIS,CLIP_DEFAULT_PRECIS,ANTIALIASED_QUALITY,0,w!("Segoe UI Variable"));
        let mut result=None;
        if !font.0.is_null(){
            let previous=SelectObject(dc,HGDIOBJ(font.0));
            if !previous.0.is_null(){
                let wide:Vec<u16>=text.encode_utf16().collect();
                let mut size=SIZE::default();
                if GetTextExtentPoint32W(dc,&wide,&mut size).as_bool()&&size.cx>0&&size.cy>0{result=Some((size.cx,size.cy));}
                SelectObject(dc,previous);
            }
            let _=DeleteObject(HGDIOBJ(font.0));
        }
        let _=DeleteDC(dc);result
    }
}
#[cfg(not(windows))]
fn tooltip_text_size(_:&str,_:i32)->Option<(i32,i32)>{None}

/// Physical premultiplied BGRA, ready for the same layered-window presenter
/// as the mixer. One bounded Unicode line, clipped with a native ellipsis.
pub fn render_tooltip(text:&str,dpi:u32,dark:bool)->Result<(u32,u32,Vec<u8>),String>{
    let clean=text.chars().map(|c|if c.is_control(){' '}else{c}).take(256).collect::<String>();
    let label=clean.trim();if label.is_empty(){return Err("Empty hover label.".into());}
    let s=dpi.clamp(48,384)as f32/96.;let t=Theme::new(dark);
    let font=(12.*s).round().max(1.)as i32;
    let (measured_w,measured_h)=tooltip_text_size(label,font).ok_or("Measure hover label failed.")?;
    let pad_x=(7.*s).ceil().max(2.)as i32;let pad_y=(5.*s).ceil().max(2.)as i32;
    let w=(measured_w+2*pad_x).clamp(2*pad_x+1,(320.*s).ceil()as i32);
    let h=(measured_h+2*pad_y).max((24.*s).ceil()as i32);
    if w<=2*pad_x||h<=2*pad_y||w>1280||h>192{return Err("Hover label geometry exceeds bounds.".into());}
    let mut out=Canvas::new(w as u32,h as u32,s)?;
    let rect=R::new(0.,0.,w as f32/s,h as f32/s);
    out.round(rect,7.,t.track,255);
    out.round(rect.inset(1.),6.,t.face,255);
    let glyph=gdi_text(label,w-2*pad_x,h-2*pad_y,font,false,t.ink,false).ok_or("Render hover label failed.")?;
    out.pix.draw_pixmap(pad_x,pad_y,glyph.as_ref(),&PixmapPaint::default(),Transform::identity(),None);
    let mut pixels=out.pix.take();for px in pixels.chunks_exact_mut(4){px.swap(0,2);}
    Ok((w as u32,h as u32,pixels))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::profile::Profile;
    use crate::model::Tile;
    use serde_json::json;
    fn fixture()->(PanelModel,Runtime){
        let mut profile=Profile::default();profile.display_slots.insert("fixture-primary".into(),1);profile.display_slots.insert("fixture-left".into(),2);profile.display_slots.insert("fixture-right".into(),3);
        let mut p=PanelModel::from_profile(1,&profile);p.present=true;p.open=true;p.opacity=100;p.edge="right".into();
        let mut rt=Runtime::default();rt.display_slots=profile.display_slots.clone();rt.present_slots.insert(1);
        rt.displays=vec![DisplayInfo{id:"fixture-left".into(),name:"Fixture left".into(),x:-1920,y:0,width:1920,height:1080,primary:false,dpi:96},DisplayInfo{id:"fixture-primary".into(),name:"Fixture primary".into(),x:0,y:0,width:2560,height:1440,primary:true,dpi:96},DisplayInfo{id:"fixture-right".into(),name:"Fixture right".into(),x:2560,y:0,width:2560,height:1440,primary:false,dpi:96}];
        for (id,icon,color,level) in [("Game","gamepad-2","cyan",74),("Music","music-2","violet",56),("Mic","mic","mint",86),("System","monitor","blue",42),("Chat","message-circle","rose",64)] {
            rt.audio.push(json!({"id":id,"label":id,"icon":icon,"color":format!("var(--{color})"),"group":"goxlr","controlId":id,"kind":"goxlr-channel","level":level,"muted":false,"enabled":true}));
        }
        rt.brightness=vec![json!({"id":"fixture-primary","level":60,"enabled":true}),json!({"id":"fixture-left","level":50,"enabled":true}),json!({"id":"fixture-right","level":80,"enabled":true})];(p,rt)
    }
    fn hit(f:&Frame,a:Action)->Rect{f.hits.iter().find(|h|h.action==a).unwrap_or_else(||panic!("Missing {a:?}")).rect}
    fn pixel(f:&Frame,x:i32,y:i32)->[u8;4]{let i=(y as usize*f.width as usize+x as usize)*4;f.pixels[i..i+4].try_into().unwrap()}
    fn overlap(a:Rect,b:Rect)->bool{a.x<b.x+b.w&&b.x<a.x+a.w&&a.y<b.y+b.h&&b.y<a.y+a.h}
    fn assert_premul(f:&Frame){assert_eq!(f.pixels.len(),f.width as usize*f.height as usize*4);assert!(f.pixels.chunks_exact(4).all(|p|p[0]<=p[3]&&p[1]<=p[3]&&p[2]<=p[3]));assert!(f.hits.iter().all(|h|h.rect.x>=0&&h.rect.y>=0&&h.rect.x+h.rect.w<=f.width as i32&&h.rect.y+h.rect.h<=f.height as i32));}
    #[test]
    fn renderer_approved_default_geometry_and_palette(){
        let(p,rt)=fixture();let f=render(&p,&rt,None,96).unwrap();assert_eq!((f.panel_rect.w,f.panel_rect.h),(220,132));assert_eq!((f.width,f.height),(277,148));assert_eq!((f.tab_rect.w,f.tab_rect.h),(44,58));
        let positions=[(14,14),(86,14),(158,14),(14,70),(86,70),(158,70)];for(i,(x,y))in positions.into_iter().enumerate(){let r=hit(&f,if i==5{Action::Settings}else{Action::Tile(i)});assert_eq!((r.x-f.panel_rect.x,r.y-f.panel_rect.y,r.w,r.h),(x,y,48,48));}
        assert_eq!(pixel(&f,f.panel_rect.x+70,f.panel_rect.y+64),[0x2c,0x1c,0x19,255]);let r=hit(&f,Action::Tile(0));assert_eq!(pixel(&f,r.x+24,r.y+9),[0x3c,0x28,0x24,255]);
        let cyan=[0xf1,0xde,0x66,255];assert!(f.pixels.chunks_exact(4).any(|px|px==cyan),"approved cyan ring color must exist");assert!(f.pixels.chunks_exact(4).any(|px|px[3]==0));assert_premul(&f);
        let scaled=render(&p,&rt,None,144).unwrap();assert_eq!((scaled.panel_rect.w,scaled.panel_rect.h),(330,198));assert_eq!((hit(&scaled,Action::Tile(0)).w,hit(&scaled,Action::Tile(0)).h),(72,72));assert_premul(&scaled);
    }
    #[test]
    fn renderer_idle_opacity_hover_and_collapsed_tab(){
        let(mut p,rt)=fixture();p.opacity=30;let idle=render(&p,&rt,None,96).unwrap();let x=idle.panel_rect.x+70;let y=idle.panel_rect.y+64;assert!((75..=78).contains(&pixel(&idle,x,y)[3]));
        let tab=render(&p,&rt,Some(&Action::Tab),96).unwrap();assert_eq!(pixel(&tab,x,y)[3],pixel(&idle,x,y)[3]);let hover=render(&p,&rt,Some(&Action::ScrollArea),96).unwrap();assert_eq!(pixel(&hover,x,y)[3],255);
        p.open=false;let closed=render(&p,&rt,None,96).unwrap();assert_eq!((closed.width,closed.height),(44,58));assert_eq!(closed.panel_rect,Rect::default());assert_eq!(closed.hits.len(),1);assert_eq!(closed.hits[0].action,Action::Tab);assert_premul(&closed);
        p.edge="top".into();let top=render(&p,&rt,None,96).unwrap();assert_eq!((top.width,top.height),(58,44));
    }
    #[test]
    fn renderer_zero_idle_opacity_shadow_tab_and_settings_ring(){
        let(mut p,mut rt)=fixture(); p.opacity=0;
        let idle=render(&p,&rt,None,96).unwrap();
        for y in 0..idle.height as i32{for x in 0..idle.width as i32{if !idle.tab_rect.contains(x,y){assert_eq!(pixel(&idle,x,y)[3],0);}}}
        assert!(idle.pixels.chunks_exact(4).any(|px|px[3]>0));let tab=idle.tab_rect;
        assert!((178..=179).contains(&pixel(&idle,tab.x+tab.w-5,tab.y+tab.h/2)[3]));
        let hover_tab=render(&p,&rt,Some(&Action::Tab),96).unwrap();assert_eq!(pixel(&hover_tab,idle.panel_rect.x+70,idle.panel_rect.y+64)[3],0);
        assert_eq!(pixel(&hover_tab,tab.x+tab.w-5,tab.y+tab.h/2)[3],255);
        let hovered_panel=render(&p,&rt,Some(&Action::ScrollArea),96).unwrap();assert_eq!(pixel(&hovered_panel,idle.panel_rect.x+70,idle.panel_rect.y+64)[3],255);
        rt.active_slot=Some(p.slot);let keyboard=render(&p,&rt,None,96).unwrap();assert_eq!(pixel(&keyboard,idle.panel_rect.x+70,idle.panel_rect.y+64)[3],255);
        rt.active_slot=None;p.view=View::Settings;p.width=206;
        let zero=render(&p,&rt,Some(&Action::ScrollArea),96).unwrap();let ring=hit(&zero,Action::Opacity);assert_eq!((ring.w,ring.h),(84,84));
        let cyan=[0xf1,0xde,0x66,255];assert!((ring.y..ring.y+ring.h).all(|y|(ring.x..ring.x+ring.w).all(|x|pixel(&zero,x,y)!=cyan)));
        p.opacity=100;let full=render(&p,&rt,None,96).unwrap();assert_eq!(hit(&full,Action::Opacity),ring);assert!((ring.y..ring.y+ring.h).any(|y|(ring.x..ring.x+ring.w).any(|x|pixel(&full,x,y)==cyan)));
        p.opacity=0;p.present=false;p.view=View::Mixer;let recovery=render(&p,&rt,None,96).unwrap();assert!(recovery.pixels.chunks_exact(4).any(|v|v[3]==255));
        p.view=View::Monitors;let monitors=render(&p,&rt,None,96).unwrap();assert!(monitors.pixels.chunks_exact(4).any(|v|v[3]==255));
    }
    #[test]
    fn renderer_independent_body_arrow_targets_auto_fold_and_startup(){
        let(mut p,mut rt)=fixture();p.opacity=0;p.arrow_opacity=0;
        let idle=render(&p,&rt,None,96).unwrap();assert!(idle.pixels.iter().all(|v|*v==0));
        let tab=idle.tab_rect;let tx=tab.x+tab.w-5;let ty=tab.y+tab.h/2;
        let arrow_hover=render(&p,&rt,Some(&Action::Tab),96).unwrap();assert_eq!(pixel(&arrow_hover,tx,ty)[3],255);
        let bx=idle.panel_rect.x+70;let by=idle.panel_rect.y+64;assert_eq!(pixel(&arrow_hover,bx,by)[3],0);
        let body_hover=render(&p,&rt,Some(&Action::ScrollArea),96).unwrap();assert_eq!(pixel(&body_hover,bx,by)[3],255);assert_eq!(pixel(&body_hover,tx,ty)[3],0);
        p.opacity=100;p.arrow_opacity=25;let independent=render(&p,&rt,None,96).unwrap();assert_eq!(pixel(&independent,bx,by)[3],255);assert!((63..=64).contains(&pixel(&independent,tx,ty)[3]));
        p.width=206;p.view=View::Settings;p.arrow_opacity=0;
        let body=render(&p,&rt,Some(&Action::Opacity),96).unwrap();let r=hit(&body,Action::Opacity);assert_eq!((r.w,r.h),(84,84));assert_eq!((body.panel_rect.w,body.panel_rect.h),(206,210));
        let cyan=[0xf1,0xde,0x66,255];let ring_pixels=|f:&Frame| (r.y..r.y+r.h).map(|y|(r.x..r.x+r.w).filter(|x|pixel(f,*x,y)==cyan).count()).sum::<usize>();
        assert!(ring_pixels(&body)>0);assert_eq!(body.tooltip.as_deref(),Some("Panel opacity · Scroll or arrow keys"));
        p.opacity_target=OpacityTarget::Arrow;let arrow=render(&p,&rt,Some(&Action::Opacity),96).unwrap();assert_eq!(r,hit(&arrow,Action::Opacity));assert_eq!(ring_pixels(&arrow),0);assert_eq!(arrow.tooltip.as_deref(),Some("Edge arrow opacity · Scroll or arrow keys"));
        for a in [Action::OpacityTargetBody,Action::OpacityTargetArrow,Action::AutoFold,Action::StartAtLogin]{let h=hit(&arrow,a.clone());assert_eq!((h.w,h.h),(44,44));assert!(h.y>=r.y+r.h);assert!(render(&p,&rt,Some(&a),96).unwrap().tooltip.is_some());}
        let opts:Vec<_>=arrow.hits.iter().filter(|h|h.action!=Action::ScrollArea).collect();for(i,a)in opts.iter().enumerate(){for b in opts.iter().skip(i+1){assert!(!overlap(a.rect,b.rect),"{:?} overlaps {:?}",a.action,b.action);}}
        let fold=hit(&arrow,Action::AutoFold);let login=hit(&arrow,Action::StartAtLogin);
        let glyph_color_count=|f:&Frame,r:Rect| (r.y..r.y+r.h).map(|y|(r.x..r.x+r.w).filter(|x|pixel(f,*x,y)==cyan).count()).sum::<usize>();
        assert_eq!(glyph_color_count(&arrow,fold),0);assert_eq!(glyph_color_count(&arrow,login),0);
        p.auto_fold=true;rt.start_at_login=true;let enabled=render(&p,&rt,Some(&Action::Opacity),96).unwrap();assert!(glyph_color_count(&enabled,fold)>0);assert!(glyph_color_count(&enabled,login)>0);assert_premul(&enabled);
        p.open=false;p.view=View::Mixer;p.arrow_opacity=0;let closed=render(&p,&rt,None,96).unwrap();assert!(closed.pixels.iter().all(|v|*v==0));assert_eq!(closed.hits.len(),1);assert_eq!(closed.hits[0].action,Action::Tab);
        let visible=render(&p,&rt,Some(&Action::Tab),96).unwrap();assert!(visible.pixels.chunks_exact(4).any(|px|px[3]==255));
    }
    #[test]
    fn renderer_compact_settings_controls_no_overlap(){
        let(mut p,rt)=fixture();p.width=206;p.view=View::Settings;let f=render(&p,&rt,None,96).unwrap();assert_eq!((f.panel_rect.w,f.panel_rect.h),(206,210));let opacity=hit(&f,Action::Opacity);assert_eq!((opacity.w,opacity.h),(84,84));let hits:Vec<_>=f.hits.iter().filter(|h|h.action!=Action::ScrollArea).collect();for(i,a)in hits.iter().enumerate(){for b in hits.iter().skip(i+1){assert!(!overlap(a.rect,b.rect),"{:?} overlaps {:?}",a.action,b.action);}}assert_premul(&f);
        p.view=View::Controls;let f=render(&p,&rt,None,96).unwrap();assert_eq!((f.panel_rect.w,f.panel_rect.h),(206,166));for a in [Action::StepAudio,Action::StepBrightness]{let r=hit(&f,a);assert_eq!((r.w,r.h),(76,76));assert!(!overlap(r,hit(&f,Action::Back)));}assert_premul(&f);
    }
    #[test]
    fn renderer_editor_picker_link_and_monitor_geometry(){
        let(mut p,mut rt)=fixture();p.view=View::Editor;let f=render(&p,&rt,None,96).unwrap();assert_eq!(f.panel_rect.w,276);assert!(f.editor_board.is_some());assert!((f.editor_x_scale-200./144.).abs()<0.001);assert!(f.hits.iter().any(|h|h.action==Action::EditTile(0)));assert!(f.hits.iter().any(|h|h.action==Action::Add));assert_premul(&f);
        p.view=View::Picker;p.picker=Picker::Icon;let f=render(&p,&rt,None,96).unwrap();assert_eq!(f.hits.iter().filter(|h|matches!(h.action,Action::Option(_))).count(),PICKER_ICONS.len());assert_premul(&f);
        p.picker=Picker::Add;p.source_group="brightness".into();let f=render(&p,&rt,None,96).unwrap();assert!(f.hits.iter().any(|h|h.action==Action::Option("display:1".into())));assert!(f.hits.iter().any(|h|h.action==Action::Option("display:2".into())));
        p.tiles.push(Tile{id:"b".into(),source:Some("display:1".into()),icon:"sun".into(),x:0.,y:0.});p.selected=p.tiles.len()-1;p.picker=Picker::Link;rt.brightness_links=vec![vec![1,2]];let f=render(&p,&rt,None,96).unwrap();assert!(!f.hits.iter().any(|h|h.action==Action::Option("display:1".into())));assert!(f.hits.iter().any(|h|h.action==Action::Option("display:2".into())));assert_premul(&f);
        p.view=View::Monitors;let f=render(&p,&rt,None,96).unwrap();assert_eq!(f.panel_rect.w,440);for s in [1,2,3]{assert!(f.hits.iter().any(|h|h.action==Action::Monitor(s)));}assert_premul(&f);
    }
    #[test]
    fn renderer_clips_large_board_and_keeps_disabled_sources(){
        let(mut p,mut rt)=fixture();p.view=View::Mixer;rt.audio[0]["enabled"]=json!(false);rt.audio[0]["level"]=Value::Null;let f=render(&p,&rt,None,96).unwrap();assert_eq!((f.panel_rect.w,f.panel_rect.h),(220,132));assert!(!f.hits.iter().any(|h|h.action==Action::Tile(0)));assert_premul(&f);
        p.view=View::Editor;p.canvas_rows=4096;p.scroll=30_000.;let f=render(&p,&rt,None,96).unwrap();assert!(f.height<=1440&&f.scroll_max>0.);assert_premul(&f);rt.displays.iter_mut().find(|d|d.primary).unwrap().height=32768;assert!(render(&p,&rt,None,96).is_err());
    }
    #[test]
    fn renderer_all_exact_lucide_paths_parse(){let raw:BTreeMap<String,Vec<String>>=serde_json::from_str(include_str!("../assets/lucide-paths.json")).unwrap();assert_eq!(raw.len(),33);for(name,paths)in raw{assert_eq!(svg_paths()[&name].len(),paths.len(),"{name}");}}
    fn mixed_fixture()->(PanelModel,Runtime){
        let(mut p,mut rt)=fixture();
        for(i,slot)in [2,1,3].into_iter().enumerate(){p.tiles.push(Tile{id:format!("brightness-{slot}"),source:Some(format!("display:{slot}")),icon:"sun".into(),x:i as f32*72.,y:224.});}
        rt.brightness_links=vec![vec![1,2]]; (p,rt)
    }
    #[test]
    fn renderer_mixed_nine_geometry_tooltips_and_dark_palette(){
        let(mut p,mut rt)=mixed_fixture();
        p.opacity=30; rt.active_slot=Some(1);
        let f=render(&p,&rt,Some(&Action::Tile(7)),96).unwrap();
        assert_eq!((f.panel_rect.w,f.panel_rect.h),(220,188)); assert_eq!((f.width,f.height),(277,204));
        for i in 0..9 {let r=hit(&f,if i==5{Action::Settings}else{Action::Tile(i)});assert_eq!((r.x-f.panel_rect.x,r.y-f.panel_rect.y,r.w,r.h),(14+(i%3)as i32*72,14+(i/3)as i32*56,48,48));}
        assert_eq!(f.tooltip.as_deref(),Some("Monitor 1 Primary brightness · 60% · Linked"));
        assert_eq!(pixel(&f,f.panel_rect.x+70,f.panel_rect.y+64),[0x2c,0x1c,0x19,255]);assert_premul(&f);
        rt.audio[0]["muted"]=json!(true);
        let muted=render(&p,&rt,Some(&Action::Tile(0)),96).unwrap();assert_eq!(muted.tooltip.as_deref(),Some("Game · Muted"));assert!(muted.pixels.chunks_exact(4).any(|px|px==[0x95,0x87,0xff,255]));
        rt.displays.retain(|d|d.id!="fixture-right");
        let disconnected=render(&p,&rt,Some(&Action::Tile(8)),96).unwrap();assert_eq!(disconnected.tooltip.as_deref(),Some("Monitor 3 · Unavailable"));assert!(!disconnected.hits.iter().any(|h|h.action==Action::Tile(8)));
        p.view=View::Picker;p.picker=Picker::Link;p.selected=7;rt.brightness_links=vec![vec![1,2,3]];
        let linked=render(&p,&rt,Some(&Action::Option("display:3".into())),96).unwrap();
        assert_eq!(linked.tooltip.as_deref(),Some("Monitor 3 (unavailable)"));assert!(linked.hits.iter().any(|h|h.action==Action::Option("display:3".into())));
    }
    #[test]
    fn renderer_edges_and_tab_docking_geometry(){
        let(mut p,rt)=fixture();p.width=206;p.view=View::Edges;
        for edge in ["left","right","top","bottom"] {
            p.edge=edge.into(); let f=render(&p,&rt,None,96).unwrap();let b=f.panel_rect;let tab=f.tab_rect;
            assert_eq!((b.w,b.h),(206,166));assert_eq!((tab.w,tab.h),if matches!(edge,"left"|"right"){(44,58)}else{(58,44)});
            match edge{"left"=>assert_eq!(tab.x+tab.w+5,b.x),"right"=>assert_eq!(b.x+b.w+5,tab.x),"top"=>assert_eq!(tab.y+tab.h+5,b.y),_=>assert_eq!(b.y+b.h+5,tab.y)}
            for e in ["left","right","top","bottom"] {let a=hit(&f,Action::Edge(e.into()));assert_eq!((a.w,a.h),(44,44));assert!(!overlap(a,hit(&f,Action::Back)));}
            assert_premul(&f);
        }
    }
    #[cfg(windows)]
    #[test]
    fn renderer_tooltip_native_bgra_dpi_unicode_and_bounds(){
        let(w,h,p)=render_tooltip("Game",96,true).unwrap();
        assert!((25..=100).contains(&w));assert!((24..=40).contains(&h));assert_eq!(p.len(),w as usize*h as usize*4);
        assert_eq!(p[3],0);assert!(p.chunks_exact(4).all(|px|px[0]<=px[3]&&px[1]<=px[3]&&px[2]<=px[3]));
        assert!(p.chunks_exact(4).any(|px|px==[0x3c,0x28,0x24,255]));assert!(p.chunks_exact(4).any(|px|px==[0xfa,0xed,0xec,255]));
        let(large_w,large_h,_)=render_tooltip("Game",192,true).unwrap();assert!(large_w>w&&large_h>h);
        let(short_w,_,_)=render_tooltip("Monitor 3",96,true).unwrap();assert!(short_w>w);
        let(long_w,long_h,p)=render_tooltip(&"Écran 3 🎛 مرحبا\n".repeat(300),96,false).unwrap();assert!(long_w<=320&&long_h<=48);assert_eq!(p.len(),long_w as usize*long_h as usize*4);assert!(p.chunks_exact(4).all(|px|px[0]<=px[3]&&px[1]<=px[3]&&px[2]<=px[3]));
        assert!(render_tooltip(" \n\t ",96,true).is_err());
    }
    #[test]
    fn renderer_visual_fixtures(){
        let Some(dir)=std::env::var_os("GOXLR_RENDER_FIXTURE_DIR")else{return;};let dir=std::path::PathBuf::from(dir);std::fs::create_dir_all(&dir).unwrap();let(mut p,rt)=fixture();
        for (name,view,width) in [("native-mixer",View::Mixer,250),("native-settings",View::Settings,206),("native-controls",View::Controls,206),("native-editor",View::Editor,250)]{p.view=view;p.width=width;let f=render(&p,&rt,None,96).unwrap();let mut data=f.pixels.clone();for px in data.chunks_exact_mut(4){px.swap(0,2);}let pix=Pixmap::from_vec(data,IntSize::from_wh(f.width,f.height).unwrap()).unwrap();pix.save_png(dir.join(format!("{name}.png"))).unwrap();let meta=json!({"width":f.width,"height":f.height,"panel_rect":f.panel_rect,"tab_rect":f.tab_rect,"hits":f.hits,"tooltip":f.tooltip});std::fs::write(dir.join(format!("{name}.json")),serde_json::to_vec_pretty(&meta).unwrap()).unwrap();}
        let (mut arrow,mut rt)=fixture();arrow.view=View::Settings;arrow.width=206;arrow.opacity_target=OpacityTarget::Arrow;arrow.arrow_opacity=40;arrow.auto_fold=true;rt.start_at_login=true;let f=render(&arrow,&rt,None,96).unwrap();let mut data=f.pixels.clone();for px in data.chunks_exact_mut(4){px.swap(0,2);}let pix=Pixmap::from_vec(data,IntSize::from_wh(f.width,f.height).unwrap()).unwrap();pix.save_png(dir.join("native-settings-arrow.png")).unwrap();let meta=json!({"width":f.width,"height":f.height,"panel_rect":f.panel_rect,"tab_rect":f.tab_rect,"hits":f.hits});std::fs::write(dir.join("native-settings-arrow.json"),serde_json::to_vec_pretty(&meta).unwrap()).unwrap();
        let (p,rt)=mixed_fixture();let f=render(&p,&rt,None,96).unwrap();let mut data=f.pixels.clone();for px in data.chunks_exact_mut(4){px.swap(0,2);}let pix=Pixmap::from_vec(data,IntSize::from_wh(f.width,f.height).unwrap()).unwrap();pix.save_png(dir.join("native-mixed-nine.png")).unwrap();let meta=json!({"width":f.width,"height":f.height,"panel_rect":f.panel_rect,"tab_rect":f.tab_rect,"hits":f.hits});std::fs::write(dir.join("native-mixed-nine.json"),serde_json::to_vec_pretty(&meta).unwrap()).unwrap();
    }
}
