//! what titan-carrier makes of networks: `lookup MCC MNC ...` (pairs)
fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    for p in a.chunks(2) {
        let c = titan_carrier::Carrier::new(&p[0], &p[1]);
        println!("{}{}: name {:?}, data {:?}, ims {}, home {}, xcap {}, bsf {}, imei header {:?}", c.mcc, c.mnc, c.name, c.data_apn, c.ims_apn, c.home_domain(), c.xcap, c.bsf, c.xcap_imei_header);
    }
}
