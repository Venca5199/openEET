import sys, base64, hashlib
from lxml import etree
NS={'s':'http://schemas.xmlsoap.org/soap/envelope/','ds':'http://www.w3.org/2000/09/xmldsig#','v4':'http://fs.gov.cz/eet/schema/v4','ec':'http://www.w3.org/2001/10/xml-exc-c14n#'}
xsd = etree.XMLSchema(etree.parse(sys.argv[1]))
for f in sys.argv[2:]:
    raw=open(f,'rb').read()
    doc=etree.fromstring(raw)
    body=doc.find('s:Body',NS); si=doc.find('.//ds:SignedInfo',NS)
    def prefixes(el):
        inc=el.find('.//ec:InclusiveNamespaces',NS) if el is not None else None
        return inc.get('PrefixList').split() if inc is not None else None
    tr=si.find('.//ds:Transform',NS); cm=si.find('ds:CanonicalizationMethod',NS)
    cb=etree.tostring(body,method='c14n',exclusive=True,inclusive_ns_prefixes=prefixes(tr))
    d=base64.b64encode(hashlib.sha256(cb).digest()).decode()
    stated=si.find('.//ds:DigestValue',NS).text
    csi=etree.tostring(si,method='c14n',exclusive=True,inclusive_ns_prefixes=prefixes(cm))
    trzba=body.find('v4:Trzba',NS)
    ok_xsd=xsd.validate(etree.fromstring(etree.tostring(trzba)))
    print(f, 'digest_ok', d==stated, 'xsd_ok', ok_xsd, xsd.error_log.last_error if not ok_xsd else '')
    if raw.find(cb)>=0: print('  body bytes identical to c14n')
    print('  signedinfo bytes identical to c14n', raw.find(csi)>=0)
